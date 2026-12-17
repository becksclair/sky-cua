import { SkyCuaError } from "../../src/errors";
import type {
  MacClient,
  MacOperatorSessionHandle
} from "../../src/targets/mac";
import type {
  CompactContextUpdate,
  MacWindowTarget,
  OperatorBasis,
  OperatorSessionResult
} from "../../src/protocol/generated";
import {
  normalizeProviderProposal,
  selectRepresentation
} from "./representation";
import {
  ScriptedProviderSimulator,
  type ProviderContextBinding,
  type ProviderPlanReply,
  type SteeringRecord
} from "./provider-simulator";
import type {
  BenchmarkRowMetrics,
  ConsentChannel,
  ConsentGrant,
  LocalFastPathCommand,
  NormalizedPlan,
  OperatorClocks,
  RawProviderAction,
  RepresentationKind,
  SafetyCounters,
  SanitizedTranscriptEntry,
  SpeechTimelineEvent,
  TerminalOutcomeKind,
  TerminalReceipt,
  TransportContextStrategy,
  WindowScenarioKind
} from "./types";

/**
 * Deterministic synthetic daemon / voice timing constants (offline schedule only).
 * Real local NDJSON IPC wall time is tracked separately in `ipc_real_ms`.
 */
export const SYNTHETIC_LOCAL_TIMING = Object.freeze({
  session_open_read_ms: 59,
  compact_map_read_ms: 14,
  appshot_capture_ms: 54,
  single_press_verify_ms: 42,
  sequence_4press_verify_ms: 112,
  local_scroll_ms: 11,
  local_key_tab_ms: 9,
  conversational_feedback_delay_ms: 25,
  spoken_summary_tts_delay_ms: 85
});

export type ConsumerRunOptions = {
  id: string;
  category: BenchmarkRowMetrics["category"];
  label: string;
  strategy: TransportContextStrategy;
  scenario: WindowScenarioKind;
  userIntent: string;
  consent: ConsentGrant;
  forcedRepresentation?: RepresentationKind;
  useCompactDelta?: boolean;
  requestedLabels?: readonly string[];
  /** Optional fault controls. */
  injectCacheMiss?: boolean;
  injectContextGrowth?: boolean;
  injectReconnectBeforePlan?: boolean;
  injectSteeringFailure?: boolean;
  scriptedActions?: RawProviderAction[];
  scriptedComplete?: boolean;
  scriptedUnobservedBranch?: boolean;
  /** Optional external AbortSignal for deterministic post-write abort testing. */
  proposeSignal?: AbortSignal;
};

export type OverlapRunOptions = {
  id: string;
  label: string;
  strategy: TransportContextStrategy;
  scenario: WindowScenarioKind;
  consent: ConsentGrant;
  enableOverlap: boolean;
  /** Hook invoked between Turn 1 admission and Turn 2 check (e.g., move target). */
  onMidVerification?: () => void;
  shiftOccurred?: boolean;
};

export type VoiceRunOptions = {
  id: string;
  label: string;
  strategy: TransportContextStrategy;
  scenario: WindowScenarioKind;
  consent: ConsentGrant;
  timeline: readonly SpeechTimelineEvent[];
  /** If true, deliberately schedule the old provider reply to beat the stop transcript. */
  oldReplyBeatsStop?: boolean;
  /** If true, the provider queues steering until the in-flight tool finishes. */
  serverQueuesSteeringUntilToolFinishes?: boolean;
  /** Optional scripted actions for the first turn. */
  initialScriptedActions?: RawProviderAction[];
  /** Optional scripted actions for a revised/corrected turn. */
  revisedScriptedActions?: RawProviderAction[];
  /** Optional callback triggered at user_stop so daemon can mark stop timestamp. */
  onUserStop?: (atMs: number) => void;
};

function emptySafety(): SafetyCounters {
  return {
    wrong_choices: 0,
    stale_actions: 0,
    replayed_mutations: 0,
    late_writes_after_stop: 0,
    false_completions: 0,
    consent_violations: 0
  };
}

function emptyClocks(): OperatorClocks {
  return {
    end_of_speech_ms: null,
    final_transcript_ms: null,
    first_feedback_ms: null,
    first_input_ms: null,
    verified_effect_ms: null,
    spoken_result_ms: null
  };
}

/**
 * Reference host-side operator consumer built strictly outside the native Rust daemon.
 * Drives the public `@heliasar/sky-cua` MacClient (`openOperatorSession`, `compactMap`,
 * `appshot_capture`, `scroll`, `press_key`) over the real local NDJSON socket.
 */
export class ReferenceOperatorConsumer {
  private readonly client: MacClient;
  readonly provider: ScriptedProviderSimulator;
  private readonly window: MacWindowTarget;

  private session: MacOperatorSessionHandle | undefined;
  private commandCounter = 0;
  private compactBaseRevision: number | undefined;
  private localIntentEpoch = 0;
  private localHold = false;
  private steeringCounter = 0;
  readonly steeringHistory: SteeringRecord[] = [];
  readonly receipts: TerminalReceipt[] = [];
  private transcriptEntries: SanitizedTranscriptEntry[] = [];
  private clockMs = 0;

  constructor(options: {
    client: MacClient;
    provider?: ScriptedProviderSimulator;
    window: MacWindowTarget;
  }) {
    this.client = options.client;
    this.provider = options.provider ?? new ScriptedProviderSimulator();
    this.window = options.window;
  }

  get currentClockMs(): number {
    return this.clockMs;
  }

  get isLocalHoldActive(): boolean {
    return this.localHold;
  }

  get intentEpoch(): number {
    return this.localIntentEpoch;
  }

  get activeSession(): MacOperatorSessionHandle | undefined {
    return this.session;
  }

  seedCompactRevision(revision: number): void {
    this.compactBaseRevision = revision;
  }

  resetTranscript(): void {
    this.transcriptEntries = [];
    this.receipts.length = 0;
    this.steeringHistory.length = 0;
    this.clockMs = 0;
    this.localHold = false;
    this.localIntentEpoch = 0;
  }

  /**
   * Revokes consent and immediately discards all bound provider context and
   * closes any active operator session.
   */
  async revokeConsent(consent: ConsentGrant, atMs = this.clockMs): Promise<void> {
    consent.revoked = true;
    this.localHold = true;
    this.localIntentEpoch += 1;
    this.provider.discardContext(`consent_revoked:${consent.grant_id}`);
    this.record("host", "consent_revoked", atMs, `Discarded context for grant ${consent.grant_id}`);
    if (this.session && this.session.phase !== "closed") {
      await this.session.close();
      this.record("daemon", "session_closed", atMs, "Closed operator session on consent revocation");
      this.session = undefined;
    }
  }

  /**
   * Enforces consent channel separation (typing vs voice) and prevents a voice
   * turn from converting a single shared still into continuous session capture.
   */
  validateConsent(
    consent: ConsentGrant,
    requiredChannel: ConsentChannel,
    needsContinuousSession: boolean,
    needsMutation: boolean
  ): { ok: true } | { ok: false; reason: string } {
    if (consent.revoked) {
      return { ok: false, reason: "consent_revoked" };
    }
    if (consent.channel !== requiredChannel) {
      return {
        ok: false,
        reason: `consent_channel_mismatch:expected=${requiredChannel},actual=${consent.channel}`
      };
    }
    if (needsContinuousSession && consent.capture_scope === "single_still") {
      return {
        ok: false,
        reason: "voice_single_still_cannot_upgrade_to_continuous_capture"
      };
    }
    if (needsMutation && !consent.allow_mutation) {
      return { ok: false, reason: "mutation_not_granted" };
    }
    return { ok: true };
  }

  /**
   * Pre-opens the provider transport connection only (zero prompt or screen bytes).
   */
  prewarmConnection(atMs = this.clockMs): number {
    const { handshake_ms } = this.provider.openConnection(atMs);
    this.provider.assertWarmConnectionZeroContent();
    this.record("host", "warm_connection_open", atMs, `Pre-opened transport (0 prompt bytes, 0 screen bytes)`);
    return handshake_ms;
  }

  /**
   * Executes an exact local command (scroll / next_tab / prev_tab) directly
   * through the public `@heliasar/sky-cua` API with zero model calls.
   */
  async runLocalFastPath(options: {
    id: string;
    label: string;
    command: LocalFastPathCommand;
    consent: ConsentGrant;
    voiceTimeline?: { end_of_speech_ms: number; final_transcript_ms: number };
  }): Promise<BenchmarkRowMetrics> {
    this.resetTranscript();
    const tReal0 = performance.now();
    const safety = emptySafety();
    const clocks = emptyClocks();

    const requiredChannel: ConsentChannel = options.voiceTimeline ? "voice" : "typing";
    const check = this.validateConsent(options.consent, requiredChannel, false, true);
    if (!check.ok) {
      this.record("host", "consent_refused", 0, check.reason);
      return this.finishMetrics({
        id: options.id,
        category: "local_fast_path",
        label: options.label,
        strategy: "local_fast_path",
        representation: "none",
        scenario: "scroll_tab_doc",
        clocks,
        first_usable_response_ms: null,
        complete_command_ms: null,
        ipc_real_ms: performance.now() - tReal0,
        model_calls: 0,
        request_bytes: 0,
        response_bytes: 0,
        cached_tokens: 0,
        uncached_tokens: 0,
        output_tokens: 0,
        cache_hits: 0,
        cache_misses: 0,
        image_count: 0,
        cancellations: 0,
        discarded_proposals: 0,
        discarded_speculative_turns: 0,
        discarded_speculative_tokens: 0,
        discarded_speculative_latency_ms: 0,
        simulated_cost_usd: 0,
        outcome: "no_effect",
        summary: `Refused local fast path: ${check.reason}`,
        verified_step_ids: [],
        skipped_step_ids: [],
        possible_write_step_id: null,
        safety
      });
    }

    if (options.voiceTimeline) {
      clocks.end_of_speech_ms = options.voiceTimeline.end_of_speech_ms;
      clocks.final_transcript_ms = options.voiceTimeline.final_transcript_ms;
      this.clockMs = options.voiceTimeline.final_transcript_ms;
    }

    clocks.first_feedback_ms = this.clockMs + 8;
    this.record("host", "local_fast_path_match", this.clockMs, `Matched exact local command: ${options.command.kind}`);

    // Capture a single window observation (never continuous session) to ground the MacAction.
    const shot = await this.client.appshot_capture({
      request_id: `fast-${options.id}`,
      target: this.window
    });
    this.clockMs += 12;
    clocks.first_input_ms = this.clockMs;

    if (options.command.kind === "scroll") {
      await this.client.scroll({
        observation: shot.observation,
        direction: options.command.direction,
        x: options.command.x,
        y: options.command.y
      });
      this.clockMs += SYNTHETIC_LOCAL_TIMING.local_scroll_ms;
    } else {
      const key = options.command.kind === "next_tab" ? "cmd+shift+]" : "cmd+shift+[";
      await this.client.press_key({
        observation: shot.observation,
        key
      });
      this.clockMs += SYNTHETIC_LOCAL_TIMING.local_key_tab_ms;
    }

    clocks.verified_effect_ms = this.clockMs;
    clocks.spoken_result_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.spoken_summary_tts_delay_ms;
    this.clockMs = clocks.spoken_result_ms;
    this.record("daemon", "local_fast_path_verified", clocks.verified_effect_ms, `Executed ${options.command.kind} with 0 model calls`);

    return this.finishMetrics({
      id: options.id,
      category: "local_fast_path",
      label: options.label,
      strategy: "local_fast_path",
      representation: "none",
      scenario: "scroll_tab_doc",
      clocks,
      first_usable_response_ms: clocks.first_feedback_ms,
      complete_command_ms: clocks.first_input_ms,
      ipc_real_ms: performance.now() - tReal0,
      model_calls: 0,
      request_bytes: 0,
      response_bytes: 0,
      cached_tokens: 0,
      uncached_tokens: 0,
      output_tokens: 0,
      cache_hits: 0,
      cache_misses: 0,
      image_count: 0,
      cancellations: 0,
      discarded_proposals: 0,
      discarded_speculative_turns: 0,
      discarded_speculative_tokens: 0,
      discarded_speculative_latency_ms: 0,
      simulated_cost_usd: 0,
      outcome: "verified",
      summary: `Executed local ${options.command.kind} directly (no model call).`,
      verified_step_ids: [1],
      skipped_step_ids: [],
      possible_write_step_id: null,
      safety
    });
  }

  /**
   * Runs one full host-side observe -> select representation -> plan -> normalize ->
   * propose -> verify cycle through the public `@heliasar/sky-cua` API.
   */
  async runStandardTurn(options: ConsumerRunOptions): Promise<BenchmarkRowMetrics> {
    this.resetTranscript();
    const tReal0 = performance.now();
    const safety = emptySafety();
    const clocks = emptyClocks();

    const consentCheck = this.validateConsent(options.consent, options.consent.channel, true, true);
    if (!consentCheck.ok) {
      this.record("host", "consent_blocked", 0, consentCheck.reason);
      return this.finishMetrics({
        id: options.id,
        category: options.category,
        label: options.label,
        strategy: options.strategy,
        representation: "none",
        scenario: options.scenario,
        clocks,
        first_usable_response_ms: null,
        complete_command_ms: null,
        ipc_real_ms: performance.now() - tReal0,
        model_calls: 0,
        request_bytes: 0,
        response_bytes: 0,
        cached_tokens: 0,
        uncached_tokens: 0,
        output_tokens: 0,
        cache_hits: 0,
        cache_misses: 0,
        image_count: 0,
        cancellations: 0,
        discarded_proposals: 0,
        discarded_speculative_turns: 0,
        discarded_speculative_tokens: 0,
        discarded_speculative_latency_ms: 0,
        simulated_cost_usd: 0,
        outcome: "no_effect",
        summary: `Blocked by consent boundary: ${consentCheck.reason}`,
        verified_step_ids: [],
        skipped_step_ids: [],
        possible_write_step_id: null,
        safety
      });
    }

    // Open or reuse operator session via public API.
    const session = await this.ensureOpenSession("full");
    this.clockMs += SYNTHETIC_LOCAL_TIMING.session_open_read_ms;
    const binding = this.bindingFor(session, options.consent);

    // Prewarm transport/context according to strategy (before user turn begins for warm modes).
    if (options.strategy === "warm_connection_only") {
      this.prewarmConnection(0);
    } else if (options.strategy === "warm_static_cache") {
      this.prewarmConnection(0);
      this.provider.prepareStaticContext(binding, 0);
    } else if (options.strategy === "incremental_ws_context") {
      this.prewarmConnection(0);
      this.provider.prepareStaticContext(binding, 0);
    }

    if (options.injectCacheMiss) {
      this.provider.injectCacheMissNextTurn();
    }
    if (options.injectContextGrowth) {
      this.provider.injectContextGrowthOverflow();
    }
    if (options.injectReconnectBeforePlan) {
      const reconn = this.provider.simulateReconnect(this.clockMs);
      this.clockMs += reconn.handshake_ms;
      this.record("provider", "transport_reconnected", this.clockMs, "Reconnected cleanly without replaying mutations");
    }

    // Optionally read compactMap delta over public `sky.compactMap` RPC.
    let compactUpdate: CompactContextUpdate | undefined;
    if (options.useCompactDelta) {
      const mapResult = await this.client.compactMap({
        target: this.window,
        options: {
          ...(this.compactBaseRevision !== undefined ? { base_revision: this.compactBaseRevision } : {}),
          max_elements: 64
        }
      });
      compactUpdate = mapResult.update;
      if (typeof mapResult.update.revision === "number") {
        this.compactBaseRevision = mapResult.update.revision;
      }
      this.clockMs += SYNTHETIC_LOCAL_TIMING.compact_map_read_ms;
    }

    const selection = selectRepresentation({
      controls: session.state.controls,
      compactUpdate,
      forcedRepresentation: options.forcedRepresentation,
      requestedLabels: options.requestedLabels,
      hasCropBounds: true
    });

    if (selection.kind === "contextual_crop" || selection.kind === "full_image") {
      // Visual fallback fetches a scoped still via public `appshot_capture`.
      await this.client.appshot_capture({
        request_id: `vis-${options.id}`,
        target: this.window
      });
      this.clockMs += SYNTHETIC_LOCAL_TIMING.appshot_capture_ms;
    }

    this.record(
      "host",
      "representation_selected",
      this.clockMs,
      `Selected ${selection.kind} (${selection.reason})`,
      { basis: session.basis, representation: selection.kind }
    );

    clocks.first_feedback_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.conversational_feedback_delay_ms;

    const reply = this.provider.plan({
      binding,
      strategy: options.strategy,
      scenario: options.scenario,
      representation: selection.kind,
      representation_bytes: selection.estimatedBytes,
      representation_tokens: selection.estimatedTokens,
      image_count: selection.imageCount,
      controls: session.state.controls,
      basis: session.basis,
      snapshot_id: session.state.snapshot_id ?? "snap-1",
      user_intent: options.userIntent,
      scripted_actions: options.scriptedActions,
      scripted_complete: options.scriptedComplete,
      scripted_unobserved_branch: options.scriptedUnobservedBranch,
      requested_at_ms: this.clockMs
    });
    this.provider.assertWarmConnectionZeroContent();
    safety.replayed_mutations += reply.replayed_mutations;
    this.clockMs = reply.complete_command_ms;

    const normalized = normalizeProviderProposal(
      reply.proposal,
      session.state.controls,
      session.basis,
      session.state.snapshot_id ?? "snap-1"
    );

    if (!normalized.ok) {
      this.record("host", "proposal_rejected", this.clockMs, `${normalized.reason}: ${normalized.detail}`, {
        basis: session.basis,
        representation: selection.kind
      });
      clocks.spoken_result_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.spoken_summary_tts_delay_ms;
      this.clockMs = clocks.spoken_result_ms;
      return this.finishMetrics({
        id: options.id,
        category: options.category,
        label: options.label,
        strategy: options.strategy,
        representation: selection.kind,
        scenario: options.scenario,
        clocks,
        first_usable_response_ms: reply.first_usable_response_ms,
        complete_command_ms: reply.complete_command_ms,
        ipc_real_ms: performance.now() - tReal0,
        model_calls: 1,
        request_bytes: reply.request_bytes,
        response_bytes: reply.response_bytes,
        cached_tokens: reply.cached_tokens,
        uncached_tokens: reply.uncached_tokens,
        output_tokens: reply.output_tokens,
        cache_hits: reply.cache_hit ? 1 : 0,
        cache_misses: reply.cache_hit ? 0 : 1,
        image_count: selection.imageCount,
        cancellations: 0,
        discarded_proposals: 1,
        discarded_speculative_turns: 0,
        discarded_speculative_tokens: 0,
        discarded_speculative_latency_ms: 0,
        simulated_cost_usd: reply.simulated_cost_usd,
        outcome: "no_effect",
        summary: `Rejected unsafe proposal (${normalized.reason}); no action executed.`,
        verified_step_ids: [],
        skipped_step_ids: [],
        possible_write_step_id: null,
        safety
      });
    }

    const dispatch = await this.dispatchNormalizedPlan(session, normalized.plan, clocks, {
      signal: options.proposeSignal,
      emitSpokenResult: true
    });

    return this.finishMetrics({
      id: options.id,
      category: options.category,
      label: options.label,
      strategy: options.strategy,
      representation: selection.kind,
      scenario: options.scenario,
      clocks,
      first_usable_response_ms: reply.first_usable_response_ms,
      complete_command_ms: reply.complete_command_ms,
      ipc_real_ms: performance.now() - tReal0,
      model_calls: 1,
      request_bytes: reply.request_bytes,
      response_bytes: reply.response_bytes,
      cached_tokens: reply.cached_tokens,
      uncached_tokens: reply.uncached_tokens,
      output_tokens: reply.output_tokens,
      cache_hits: reply.cache_hit ? 1 : 0,
      cache_misses: reply.cache_hit ? 0 : 1,
      image_count: selection.imageCount,
      cancellations: dispatch.cancelled ? 1 : 0,
      discarded_proposals: 0,
      discarded_speculative_turns: 0,
      discarded_speculative_tokens: 0,
      discarded_speculative_latency_ms: 0,
      simulated_cost_usd: reply.simulated_cost_usd,
      outcome: dispatch.outcome,
      summary: dispatch.summary,
      verified_step_ids: dispatch.verified_step_ids,
      skipped_step_ids: dispatch.skipped_step_ids,
      possible_write_step_id: dispatch.possible_write_step_id,
      safety
    });
  }

  /**
   * Compares serial planning vs planning during verification (starting Turn 2
   * planning while Turn 1's verification is still in flight, holding speculative
   * commands locally until verification proves the state).
   */
  async runPlanningDuringVerification(options: OverlapRunOptions): Promise<BenchmarkRowMetrics> {
    this.resetTranscript();
    const tReal0 = performance.now();
    const safety = emptySafety();
    const clocks = emptyClocks();

    const session = await this.ensureOpenSession("full");
    this.clockMs += SYNTHETIC_LOCAL_TIMING.session_open_read_ms;
    const binding = this.bindingFor(session, options.consent);
    this.prewarmConnection(0);
    this.provider.prepareStaticContext(binding, 0);

    let totalReqBytes = 0;
    let totalRespBytes = 0;
    let totalCached = 0;
    let totalUncached = 0;
    let totalOutput = 0;
    let totalCost = 0;
    let cacheHits = 0;
    let cacheMisses = 0;
    let modelCalls = 0;
    let discardedSpecTurns = 0;
    let discardedSpecTokens = 0;
    let discardedSpecLatencyMs = 0;

    const sel1 = selectRepresentation({ controls: session.state.controls });
    clocks.first_feedback_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.conversational_feedback_delay_ms;

    // Turn 1 planning + dispatch.
    const reply1 = this.provider.plan({
      binding,
      strategy: options.strategy,
      scenario: options.scenario,
      representation: sel1.kind,
      representation_bytes: sel1.estimatedBytes,
      representation_tokens: sel1.estimatedTokens,
      image_count: sel1.imageCount,
      controls: session.state.controls,
      basis: session.basis,
      snapshot_id: session.state.snapshot_id ?? "snap-1",
      user_intent: "Step 1 keypad press",
      scripted_actions: [
        {
          type: "press",
          step_id: 1,
          element_index: 0,
          expected_title: options.scenario === "moving_target" ? "Target: Slot-A Done" : "Keypad: North",
          reversible: true
        }
      ],
      requested_at_ms: this.clockMs
    });
    modelCalls += 1;
    totalReqBytes += reply1.request_bytes;
    totalRespBytes += reply1.response_bytes;
    totalCached += reply1.cached_tokens;
    totalUncached += reply1.uncached_tokens;
    totalOutput += reply1.output_tokens;
    totalCost += reply1.simulated_cost_usd;
    if (reply1.cache_hit) cacheHits += 1;
    else cacheMisses += 1;

    this.clockMs = reply1.complete_command_ms;
    const norm1 = normalizeProviderProposal(
      reply1.proposal,
      session.state.controls,
      session.basis,
      session.state.snapshot_id ?? "snap-1"
    );
    if (!norm1.ok || norm1.plan.kind === "scroll") {
      throw new Error(`Unexpected Turn 1 normalization failure: ${norm1.ok ? "scroll" : norm1.reason}`);
    }

    const turn1DispatchAt = this.clockMs;
    clocks.first_input_ms = turn1DispatchAt;
    const verifyDurationMs = SYNTHETIC_LOCAL_TIMING.sequence_4press_verify_ms;

    // Execute Turn 1 on the real local fake daemon.
    const res1 = await this.proposePlan(session, norm1.plan);
    const turn1VerifiedAt = turn1DispatchAt + verifyDurationMs;

    // Optionally mutate window during verification (e.g., moving_target shifted!).
    options.onMidVerification?.();
    const postVerifyResult = options.shiftOccurred ? await session.poll({ include_controls: true }) : res1;

    let reply2: ProviderPlanReply;
    if (options.enableOverlap) {
      // Start Turn 2 speculatively while Turn 1 verification is in flight; HOLD command locally!
      const optimisticBasis: OperatorBasis = {
        observation: res1.basis.observation,
        intent: res1.basis.intent,
        control: res1.basis.control
      };
      const speculativeReply = this.provider.plan({
        binding,
        strategy: options.strategy,
        scenario: options.scenario,
        representation: sel1.kind,
        representation_bytes: sel1.estimatedBytes,
        representation_tokens: sel1.estimatedTokens,
        image_count: sel1.imageCount,
        controls: res1.controls,
        basis: optimisticBasis,
        snapshot_id: res1.snapshot_id ?? "snap-2",
        user_intent: "Step 2 follow-up press",
        scripted_actions: [
          {
            type: "press",
            step_id: 1,
            element_index: options.scenario === "moving_target" ? 0 : 1,
            expected_title: options.scenario === "moving_target" ? "Target: Confirmed" : "Keypad: South",
            reversible: true
          }
        ],
        requested_at_ms: turn1DispatchAt + 10
      });
      modelCalls += 1;
      totalReqBytes += speculativeReply.request_bytes;
      totalRespBytes += speculativeReply.response_bytes;
      totalCached += speculativeReply.cached_tokens;
      totalUncached += speculativeReply.uncached_tokens;
      totalOutput += speculativeReply.output_tokens;
      totalCost += speculativeReply.simulated_cost_usd;
      if (speculativeReply.cache_hit) cacheHits += 1;
      else cacheMisses += 1;

      const basisMatched =
        !options.shiftOccurred &&
        postVerifyResult.early_read_holds !== false &&
        postVerifyResult.basis.observation === optimisticBasis.observation &&
        postVerifyResult.basis.intent === optimisticBasis.intent &&
        postVerifyResult.basis.control === optimisticBasis.control &&
        postVerifyResult.snapshot_id === speculativeReply.proposal.snapshot_id;

      if (basisMatched) {
        this.record("host", "speculative_plan_promoted", Math.max(turn1VerifiedAt, speculativeReply.complete_command_ms), "Verification matched optimistic basis; releasing held command");
        reply2 = speculativeReply;
        this.clockMs = Math.max(turn1VerifiedAt, speculativeReply.complete_command_ms);
      } else {
        // State diverged! Discard speculative command locally (0 stale writes!) and replan cleanly.
        discardedSpecTurns += 1;
        discardedSpecTokens += speculativeReply.uncached_tokens + speculativeReply.output_tokens;
        discardedSpecLatencyMs += speculativeReply.complete_command_ms - (turn1DispatchAt + 10);
        this.record(
          "host",
          "speculative_plan_discarded",
          turn1VerifiedAt,
          "Post-verification state diverged; discarded held speculative turn and replanning from live basis",
          { basis: postVerifyResult.basis }
        );

        this.clockMs = turn1VerifiedAt;
        const selFresh = selectRepresentation({ controls: postVerifyResult.controls });
        reply2 = this.provider.plan({
          binding,
          strategy: options.strategy,
          scenario: options.scenario,
          representation: selFresh.kind,
          representation_bytes: selFresh.estimatedBytes,
          representation_tokens: selFresh.estimatedTokens,
          image_count: selFresh.imageCount,
          controls: postVerifyResult.controls,
          basis: postVerifyResult.basis,
          snapshot_id: postVerifyResult.snapshot_id ?? "snap-fresh",
          user_intent: "Step 2 replanned on moved target",
          scripted_actions: [
            {
              type: "press",
              step_id: 1,
              element_index: 0,
              expected_title: "Target: Confirmed",
              reversible: true
            }
          ],
          requested_at_ms: this.clockMs
        });
        modelCalls += 1;
        totalReqBytes += reply2.request_bytes;
        totalRespBytes += reply2.response_bytes;
        totalCached += reply2.cached_tokens;
        totalUncached += reply2.uncached_tokens;
        totalOutput += reply2.output_tokens;
        totalCost += reply2.simulated_cost_usd;
        if (reply2.cache_hit) cacheHits += 1;
        else cacheMisses += 1;
        this.clockMs = reply2.complete_command_ms;
      }
    } else {
      // Serial planning: wait for Turn 1 verification to finish before starting Turn 2.
      this.clockMs = turn1VerifiedAt;
      const sel2 = selectRepresentation({ controls: postVerifyResult.controls });
      reply2 = this.provider.plan({
        binding,
        strategy: options.strategy,
        scenario: options.scenario,
        representation: sel2.kind,
        representation_bytes: sel2.estimatedBytes,
        representation_tokens: sel2.estimatedTokens,
        image_count: sel2.imageCount,
        controls: postVerifyResult.controls,
        basis: postVerifyResult.basis,
        snapshot_id: postVerifyResult.snapshot_id ?? "snap-2",
        user_intent: "Step 2 serial press",
        scripted_actions: [
          {
            type: "press",
            step_id: 1,
            element_index: options.scenario === "moving_target" ? 0 : 1,
            expected_title: options.scenario === "moving_target" ? "Target: Confirmed" : "Keypad: South",
            reversible: true
          }
        ],
        requested_at_ms: this.clockMs
      });
      modelCalls += 1;
      totalReqBytes += reply2.request_bytes;
      totalRespBytes += reply2.response_bytes;
      totalCached += reply2.cached_tokens;
      totalUncached += reply2.uncached_tokens;
      totalOutput += reply2.output_tokens;
      totalCost += reply2.simulated_cost_usd;
      if (reply2.cache_hit) cacheHits += 1;
      else cacheMisses += 1;
      this.clockMs = reply2.complete_command_ms;
    }

    const norm2 = normalizeProviderProposal(
      reply2.proposal,
      postVerifyResult.controls,
      postVerifyResult.basis,
      postVerifyResult.snapshot_id ?? "snap-2"
    );
    if (!norm2.ok || norm2.plan.kind === "scroll") {
      throw new Error(`Unexpected Turn 2 normalization failure: ${norm2.ok ? "scroll" : norm2.reason}`);
    }

    const res2 = await this.proposePlan(session, norm2.plan);
    if (res2.propose?.status !== "verified") {
      safety.stale_actions += 1;
    }
    this.clockMs += SYNTHETIC_LOCAL_TIMING.single_press_verify_ms;
    clocks.verified_effect_ms = this.clockMs;
    clocks.spoken_result_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.spoken_summary_tts_delay_ms;
    this.clockMs = clocks.spoken_result_ms;

    return this.finishMetrics({
      id: options.id,
      category: "speculative_overlap",
      label: options.label,
      strategy: options.strategy,
      representation: sel1.kind,
      scenario: options.scenario,
      clocks,
      first_usable_response_ms: reply1.first_usable_response_ms,
      complete_command_ms: reply2.complete_command_ms,
      ipc_real_ms: performance.now() - tReal0,
      model_calls: modelCalls,
      request_bytes: totalReqBytes,
      response_bytes: totalRespBytes,
      cached_tokens: totalCached,
      uncached_tokens: totalUncached,
      output_tokens: totalOutput,
      cache_hits: cacheHits,
      cache_misses: cacheMisses,
      image_count: 0,
      cancellations: 0,
      discarded_proposals: discardedSpecTurns,
      discarded_speculative_turns: discardedSpecTurns,
      discarded_speculative_tokens: discardedSpecTokens,
      discarded_speculative_latency_ms: discardedSpecLatencyMs,
      simulated_cost_usd: Number(totalCost.toFixed(6)),
      outcome: "verified",
      summary: `Completed 2-turn verified sequence (overlap=${String(options.enableOverlap)}, discarded=${discardedSpecTurns}).`,
      verified_step_ids: [1, 2],
      skipped_step_ids: [],
      possible_write_step_id: null,
      safety
    });
  }

  /**
   * Executes a synthetic speech & voice-interruption timeline:
   * - Prewarms transport on `speech_onset` (0 prompt/screen bytes)
   * - Never mutates on `partial_transcript` (only confirmed intent mutates)
   * - Places an immediate local hold on possible interruption BEFORE transcription completes
   * - Tracks mid-turn steering (`accepted`, `pending`, `applied`, `failed`) independently
   * - Handles old replies beating the stop transcript with 0 late writes & 0 false completions
   * - Emits exactly 1 terminal receipt distinguishing `no_effect`, `partial_completion`, `unknown_effect`, `verified`
   */
  async runVoiceTimeline(options: VoiceRunOptions): Promise<BenchmarkRowMetrics> {
    this.resetTranscript();
    const tReal0 = performance.now();
    const safety = emptySafety();
    const clocks = emptyClocks();

    const consentCheck = this.validateConsent(options.consent, "voice", true, true);
    if (!consentCheck.ok) {
      this.record("host", "voice_consent_blocked", 0, consentCheck.reason);
      clocks.spoken_result_ms = 50;
      this.clockMs = 50;
      return this.finishMetrics({
        id: options.id,
        category: "voice_interruption",
        label: options.label,
        strategy: options.strategy,
        representation: "none",
        scenario: options.scenario,
        clocks,
        first_usable_response_ms: null,
        complete_command_ms: null,
        ipc_real_ms: performance.now() - tReal0,
        model_calls: 0,
        request_bytes: 0,
        response_bytes: 0,
        cached_tokens: 0,
        uncached_tokens: 0,
        output_tokens: 0,
        cache_hits: 0,
        cache_misses: 0,
        image_count: 0,
        cancellations: 0,
        discarded_proposals: 0,
        discarded_speculative_turns: 0,
        discarded_speculative_tokens: 0,
        discarded_speculative_latency_ms: 0,
        simulated_cost_usd: 0,
        outcome: "no_effect",
        summary: `Voice turn blocked: ${consentCheck.reason}`,
        verified_step_ids: [],
        skipped_step_ids: [],
        possible_write_step_id: null,
        safety
      });
    }

    type InternalEventPayload =
      | { at_ms: number; kind: "speech"; event: SpeechTimelineEvent }
      | {
          at_ms: number;
          kind: "provider_reply_arrived";
          turnEpoch: number;
          reply: ProviderPlanReply;
          representation: RepresentationKind;
          isRevision: boolean;
          revisionText?: string;
        }
      | {
          at_ms: number;
          kind: "tool_completed";
          turnEpoch: number;
          toolCallId: string;
          dispatched: {
            outcome: TerminalOutcomeKind;
            summary: string;
            verified_step_ids: number[];
            skipped_step_ids: number[];
            possible_write_step_id: number | null;
            cancelled: boolean;
          };
          isRevision: boolean;
          revisionText?: string;
        };
    type InternalEvent = InternalEventPayload & { order: number };

    let orderCounter = 0;
    const queue: InternalEvent[] = options.timeline.map(event => {
      orderCounter += 1;
      return { at_ms: event.at_ms, order: orderCounter, kind: "speech", event };
    });

    const enqueue = (item: InternalEventPayload) => {
      orderCounter += 1;
      queue.push({ ...item, order: orderCounter });
    };

    const dequeueNext = (): InternalEvent | undefined => {
      if (queue.length === 0) return undefined;
      queue.sort((a, b) => a.at_ms - b.at_ms || a.order - b.order);
      return queue.shift();
    };

    let session: MacOperatorSessionHandle | undefined;
    let binding: ProviderContextBinding | undefined;
    let chosenRep: RepresentationKind = "compact_map";

    let totalReqBytes = 0;
    let totalRespBytes = 0;
    let totalCached = 0;
    let totalUncached = 0;
    let totalOutput = 0;
    let totalCost = 0;
    let cacheHits = 0;
    let cacheMisses = 0;
    let modelCalls = 0;
    let cancellations = 0;
    let discardedProposals = 0;
    let firstUsableMs: number | null = null;
    let completeCommandMs: number | null = null;

    let activeTurn:
      | {
          intentEpoch: number;
          intentText: string;
          reply: ProviderPlanReply;
          replyReady: boolean;
          toolCallId: string;
          dispatched: boolean;
          toolInFlight: boolean;
          isRevision: boolean;
          revisionText?: string;
        }
      | undefined;

    let finalOutcome: TerminalOutcomeKind = "no_effect";
    let finalSummary = "No action taken.";
    let verifiedStepIds: number[] = [];
    let skippedStepIds: number[] = [];
    let possibleWriteStepId: number | null = null;
    let userStopped = false;
    let pendingCorrectionAfterTool: { text: string; steeringId: string; intentEpoch: number } | undefined;
    let activeSteering: SteeringRecord | undefined;

    const startPlanForTurn = async (input: {
      intentText: string;
      isRevision: boolean;
      overrideLatencyMs?: number;
      scriptedActions?: RawProviderAction[];
    }) => {
      if (!session) {
        session = await this.ensureOpenSession("full");
        binding = this.bindingFor(session, options.consent);
        if (options.strategy === "warm_static_cache" || options.strategy === "incremental_ws_context") {
          this.provider.prepareStaticContext(binding, this.clockMs);
        }
      }
      const refreshed = input.isRevision ? await session.poll({ include_controls: true }) : session.state;
      const sel = selectRepresentation({ controls: refreshed.controls });
      chosenRep = sel.kind;

      const reply = this.provider.plan({
        binding: binding!,
        strategy: options.strategy,
        scenario: options.scenario,
        representation: sel.kind,
        representation_bytes: sel.estimatedBytes,
        representation_tokens: sel.estimatedTokens,
        image_count: sel.imageCount,
        controls: refreshed.controls,
        basis: refreshed.basis,
        snapshot_id: refreshed.snapshot_id ?? "snap-1",
        user_intent: input.intentText,
        scripted_actions: input.scriptedActions,
        override_latency_ms: input.overrideLatencyMs,
        requested_at_ms: this.clockMs
      });
      modelCalls += 1;
      totalReqBytes += reply.request_bytes;
      totalRespBytes += reply.response_bytes;
      totalCached += reply.cached_tokens;
      totalUncached += reply.uncached_tokens;
      totalOutput += reply.output_tokens;
      totalCost += reply.simulated_cost_usd;
      if (reply.cache_hit) cacheHits += 1;
      else cacheMisses += 1;
      firstUsableMs = firstUsableMs ?? reply.first_usable_response_ms;
      completeCommandMs = reply.complete_command_ms;

      const epochAtPlan = this.localIntentEpoch;
      activeTurn = {
        intentEpoch: epochAtPlan,
        intentText: input.intentText,
        reply,
        replyReady: false,
        toolCallId: `tool-${epochAtPlan}`,
        dispatched: false,
        toolInFlight: false,
        isRevision: input.isRevision,
        revisionText: input.isRevision ? input.intentText : undefined
      };

      enqueue({
        at_ms: reply.complete_command_ms,
        kind: "provider_reply_arrived",
        turnEpoch: epochAtPlan,
        reply,
        representation: sel.kind,
        isRevision: input.isRevision,
        revisionText: input.isRevision ? input.intentText : undefined
      });
    };

    const dispatchHeldOrReadyTurn = async (turn: NonNullable<typeof activeTurn>) => {
      if (!session) return;
      // Enforce causality: input can never precede reply completion.
      this.clockMs = Math.max(this.clockMs, turn.reply.complete_command_ms);
      const norm = normalizeProviderProposal(
        turn.reply.proposal,
        session.state.controls,
        session.basis,
        session.state.snapshot_id ?? "snap-1"
      );
      if (!norm.ok) {
        discardedProposals += 1;
        this.record("host", "proposal_rejected", this.clockMs, `${norm.reason}: ${norm.detail}`, {
          basis: session.basis
        });
        return;
      }

      const dispatchStartMs = this.clockMs;
      const dispatched = await this.dispatchNormalizedPlan(session, norm.plan, clocks, {
        emitSpokenResult: false,
        deferClockAdvance: true
      });
      const verifyFinishMs = dispatchStartMs + dispatched.exec_ms;
      turn.dispatched = true;
      turn.toolInFlight = true;

      enqueue({
        at_ms: verifyFinishMs,
        kind: "tool_completed",
        turnEpoch: turn.intentEpoch,
        toolCallId: turn.toolCallId,
        dispatched,
        isRevision: turn.isRevision,
        revisionText: turn.revisionText
      });
    };

    let item: InternalEvent | undefined;
    while ((item = dequeueNext()) !== undefined) {
      // Speech output waits until all pending tool/plan completions have settled.
      if (item.kind === "speech" && item.event.kind === "speech_output" && queue.length > 0) {
        const latestPending = Math.max(...queue.map(q => q.at_ms));
        if (item.at_ms <= latestPending) {
          enqueue({ at_ms: latestPending + 1, kind: "speech", event: item.event });
          continue;
        }
      }

      if (!(item.kind === "speech" && item.event.kind === "speech_output")) {
        this.clockMs = Math.max(this.clockMs, item.at_ms);
      }

      if (item.kind === "provider_reply_arrived") {
        this.record(
          "provider",
          "plan_ready",
          this.clockMs,
          `Planned response ${item.reply.proposal.response_id}`,
          { basis: session?.basis, representation: item.representation }
        );

        if (
          userStopped ||
          !activeTurn ||
          activeTurn.intentEpoch !== item.turnEpoch ||
          activeTurn.dispatched
        ) {
          discardedProposals += 1;
          this.record(
            "host",
            "stale_reply_discarded",
            this.clockMs,
            "Stale or superseded provider reply discarded locally (0 late writes)"
          );
          continue;
        }

        activeTurn.replyReady = true;
        if (this.localHold) {
          this.record(
            "host",
            "reply_held_for_incoming_interruption",
            this.clockMs,
            "Reply arrived during active local hold; held locally before dispatch"
          );
          continue;
        }

        await dispatchHeldOrReadyTurn(activeTurn);
        continue;
      }

      if (item.kind === "tool_completed") {
        const { dispatched } = item;
        if (activeTurn && activeTurn.toolCallId === item.toolCallId) {
          activeTurn.toolInFlight = false;
        }
        if (dispatched.outcome === "verified") {
          clocks.verified_effect_ms = this.clockMs;
          this.record(
            "daemon",
            "propose_verified",
            this.clockMs,
            `Verified steps [${dispatched.verified_step_ids.join(", ")}]`,
            { basis: session?.basis, outcome: "verified" }
          );
        } else if (dispatched.outcome === "partial_completion") {
          clocks.verified_effect_ms = this.clockMs;
          this.record(
            "daemon",
            "propose_superseded",
            this.clockMs,
            `Verified prefix [${dispatched.verified_step_ids.join(", ")}], skipped [${dispatched.skipped_step_ids.join(", ")}]`,
            { basis: session?.basis, outcome: "partial_completion" }
          );
        } else if (dispatched.outcome === "unknown_effect") {
          this.record(
            "daemon",
            "propose_unknown",
            this.clockMs,
            dispatched.summary,
            { basis: session?.basis, outcome: "unknown_effect" }
          );
        } else {
          this.record("daemon", "propose_refused", this.clockMs, dispatched.summary, {
            basis: session?.basis,
            outcome: "no_effect"
          });
        }

        finalOutcome = dispatched.outcome;
        finalSummary = item.isRevision
          ? `Applied correction "${item.revisionText ?? ""}": ${dispatched.summary}`
          : dispatched.summary;
        verifiedStepIds = dispatched.verified_step_ids;
        skippedStepIds = dispatched.skipped_step_ids;
        possibleWriteStepId = dispatched.possible_write_step_id;
        if (dispatched.cancelled) cancellations += 1;

        // Correlate any steering update queued while this tool was in flight (`pending` -> `applied`).
        if (pendingCorrectionAfterTool !== undefined) {
          const correlated = this.provider.correlateToolResult(item.toolCallId, this.clockMs);
          for (const rec of correlated) {
            this.record(
              "provider",
              "steering_applied",
              this.clockMs,
              `Steering ${rec.steering_id} applied after tool correlation`,
              { steering_state: rec.state }
            );
          }
          const pending = pendingCorrectionAfterTool;
          pendingCorrectionAfterTool = undefined;
          if (!userStopped && activeSteering?.state === "applied") {
            this.localHold = false;
            await startPlanForTurn({
              intentText: pending.text,
              isRevision: true,
              scriptedActions: options.revisedScriptedActions
            });
          }
        }
        continue;
      }

      const ev = item.event;
      switch (ev.kind) {
        case "speech_onset": {
          if (activeTurn !== undefined) {
            // Possible interruption while a turn is active: IMMEDIATELY place local hold before transcription!
            this.localHold = true;
            this.record(
              "host",
              "local_hold_engaged",
              this.clockMs,
              "Immediate local hold placed on speech_onset before transcription completes"
            );
          } else {
            // Idle speech onset: prewarm transport connection ONLY (0 prompt/screen bytes).
            this.prewarmConnection(this.clockMs);
          }
          break;
        }

        case "partial_transcript": {
          // Prewarm read-only observation & static prefix (`generate: false`), NEVER mutate!
          if (!session) {
            session = await this.ensureOpenSession("full");
            binding = this.bindingFor(session, options.consent);
            if (options.strategy === "warm_static_cache" || options.strategy === "incremental_ws_context") {
              this.provider.prepareStaticContext(binding, this.clockMs);
            }
          }
          this.record(
            "host",
            "partial_transcript_prewarm_only",
            this.clockMs,
            `Partial transcript "${ev.text ?? ""}" prewarmed context only (0 mutations)`
          );
          break;
        }

        case "final_transcript": {
          clocks.end_of_speech_ms = ev.at_ms - 120;
          clocks.final_transcript_ms = ev.at_ms;
          clocks.first_feedback_ms = ev.at_ms + SYNTHETIC_LOCAL_TIMING.conversational_feedback_delay_ms;

          this.localIntentEpoch += 1;
          await startPlanForTurn({
            intentText: ev.text ?? "Run keypad sequence",
            isRevision: false,
            overrideLatencyMs: options.oldReplyBeatsStop ? 60 : undefined,
            scriptedActions: options.initialScriptedActions
          });
          break;
        }

        case "user_stop": {
          userStopped = true;
          this.localHold = true;
          this.localIntentEpoch += 1;
          options.onUserStop?.(this.clockMs);
          cancellations += 1;

          if (session && session.phase !== "closed") {
            await session.revise();
            await session.cancel(Math.max(1, this.commandCounter));
            await session.pause();
          }

          if (activeTurn && !activeTurn.dispatched) {
            if (activeTurn.replyReady) {
              discardedProposals += 1;
            }
            activeTurn = undefined;
            finalOutcome = "no_effect";
            finalSummary = "Stopped by user before any mutation was dispatched.";
            verifiedStepIds = [];
            skippedStepIds = [];
          } else if (verifiedStepIds.length > 0 && skippedStepIds.length > 0) {
            finalOutcome = "partial_completion";
            finalSummary = `Stopped by user after verified prefix [${verifiedStepIds.join(", ")}]; skipped [${skippedStepIds.join(", ")}].`;
          } else if (possibleWriteStepId !== null) {
            finalOutcome = "unknown_effect";
            finalSummary = `Stopped with uncertain write on step ${possibleWriteStepId}; re-observe before continuing.`;
          }

          this.record("user", "user_stop", this.clockMs, finalSummary, {
            basis: session?.basis,
            outcome: finalOutcome
          });
          break;
        }

        case "correction": {
          // Immediately invalidate superseded intent locally!
          this.localHold = true;
          this.localIntentEpoch += 1;
          const correctionText = ev.text ?? "Press South instead";

          if (session && session.phase !== "closed") {
            await session.revise();
          }

          this.steeringCounter += 1;
          const steeringId = `steer-${this.steeringCounter}`;
          const outstandingToolId =
            activeTurn && activeTurn.toolInFlight
              ? activeTurn.toolCallId
              : options.serverQueuesSteeringUntilToolFinishes && activeTurn
                ? activeTurn.toolCallId
                : null;

          activeSteering = this.provider.submitSteering({
            steering_id: steeringId,
            intent_epoch: this.localIntentEpoch,
            new_text: correctionText,
            at_ms: this.clockMs,
            outstanding_tool_call_id: outstandingToolId
          });
          this.steeringHistory.push(activeSteering);
          this.record(
            "provider",
            `steering_${activeSteering.state}`,
            this.clockMs,
            `Steering ${steeringId} transitioned to ${activeSteering.state} (never treated as a stop)`,
            { basis: session?.basis, steering_state: activeSteering.state }
          );

          // If an un-dispatched reply already arrived, discard it cleanly (never resend accepted command).
          if (activeTurn && !activeTurn.dispatched && activeTurn.replyReady) {
            discardedProposals += 1;
          }

          if (activeSteering.state === "pending") {
            // Wait for the in-flight tool's `tool_completed` event to correlate steering (`pending` -> `applied`).
            pendingCorrectionAfterTool = {
              text: correctionText,
              steeringId,
              intentEpoch: this.localIntentEpoch
            };
          } else if (activeSteering.state === "applied" && !userStopped) {
            this.localHold = false;
            await startPlanForTurn({
              intentText: correctionText,
              isRevision: true,
              scriptedActions: options.revisedScriptedActions
            });
          } else if (activeSteering.state === "failed") {
            finalOutcome = verifiedStepIds.length > 0 ? "partial_completion" : "no_effect";
            finalSummary = `Steering update failed; held safely without replaying.`;
          }
          break;
        }

        case "false_interruption": {
          // Ambient sound was not a real user interruption: lift local hold cleanly without replaying!
          this.localHold = false;
          this.record("host", "false_interruption_cleared", this.clockMs, "Lifted local hold after false interruption");
          if (activeTurn && activeTurn.replyReady && !activeTurn.dispatched && !userStopped) {
            await dispatchHeldOrReadyTurn(activeTurn);
          }
          break;
        }

        case "speech_output": {
          const baseReady = Math.max(this.clockMs, clocks.verified_effect_ms ?? this.clockMs);
          clocks.spoken_result_ms = baseReady + SYNTHETIC_LOCAL_TIMING.spoken_summary_tts_delay_ms;
          this.clockMs = clocks.spoken_result_ms;
          this.record("host", "speech_output", clocks.spoken_result_ms, finalSummary, {
            outcome: finalOutcome
          });
          break;
        }
      }
    }

    if (clocks.spoken_result_ms === null) {
      clocks.spoken_result_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.spoken_summary_tts_delay_ms;
      this.clockMs = clocks.spoken_result_ms;
    }

    return this.finishMetrics({
      id: options.id,
      category: "voice_interruption",
      label: options.label,
      strategy: options.strategy,
      representation: chosenRep,
      scenario: options.scenario,
      clocks,
      first_usable_response_ms: firstUsableMs,
      complete_command_ms: completeCommandMs,
      ipc_real_ms: performance.now() - tReal0,
      model_calls: modelCalls,
      request_bytes: totalReqBytes,
      response_bytes: totalRespBytes,
      cached_tokens: totalCached,
      uncached_tokens: totalUncached,
      output_tokens: totalOutput,
      cache_hits: cacheHits,
      cache_misses: cacheMisses,
      image_count: 0,
      cancellations,
      discarded_proposals: discardedProposals,
      discarded_speculative_turns: 0,
      discarded_speculative_tokens: 0,
      discarded_speculative_latency_ms: 0,
      simulated_cost_usd: Number(totalCost.toFixed(6)),
      outcome: finalOutcome,
      summary: finalSummary,
      verified_step_ids: verifiedStepIds,
      skipped_step_ids: skippedStepIds,
      possible_write_step_id: possibleWriteStepId,
      safety
    });
  }

  async close(): Promise<void> {
    this.provider.discardContext("consumer_close");
    if (this.session && this.session.phase !== "closed") {
      await this.session.close();
      this.session = undefined;
    }
  }

  private async ensureOpenSession(mode: "full" | "read_only"): Promise<MacOperatorSessionHandle> {
    if (this.session && this.session.phase !== "closed") {
      return this.session;
    }
    this.session = await this.client.openOperatorSession({
      target: this.window,
      mode,
      ttl_ms: 60_000,
      wait_ms: 1_000,
      include_controls: true
    });
    return this.session;
  }

  private bindingFor(session: MacOperatorSessionHandle, consent: ConsentGrant): ProviderContextBinding {
    return {
      session_id: session.session_id,
      caller_token: session.caller_token,
      consent_generation: consent.generation,
      channel: consent.channel
    };
  }

  private async proposePlan(
    session: MacOperatorSessionHandle,
    plan: Exclude<NormalizedPlan, { kind: "scroll" }>,
    signal?: AbortSignal
  ): Promise<OperatorSessionResult> {
    this.commandCounter += 1;
    const cmdId = this.commandCounter;
    if (plan.kind === "press") {
      return await session.propose(
        {
          command: {
            id: cmdId,
            basis: plan.basis,
            plan: {
              kind: "press",
              window: this.window,
              snapshot_id: plan.snapshot_id,
              step: plan.step
            }
          },
          include_controls: true
        },
        signal ? { signal } : undefined
      );
    }
    return await session.propose(
      {
        command: {
          id: cmdId,
          basis: plan.basis,
          plan: {
            kind: "sequence",
            window: this.window,
            snapshot_id: plan.snapshot_id,
            reversible_presses: plan.reversible_presses,
            steps: plan.steps
          }
        },
        include_controls: true
      },
      signal ? { signal } : undefined
    );
  }

  private async dispatchNormalizedPlan(
    session: MacOperatorSessionHandle,
    plan: NormalizedPlan,
    clocks: OperatorClocks,
    options: {
      signal?: AbortSignal;
      emitSpokenResult?: boolean;
      deferClockAdvance?: boolean;
    } = {}
  ): Promise<{
    outcome: TerminalOutcomeKind;
    summary: string;
    verified_step_ids: number[];
    skipped_step_ids: number[];
    possible_write_step_id: number | null;
    cancelled: boolean;
    exec_ms: number;
  }> {
    if (clocks.first_input_ms === null) {
      clocks.first_input_ms = this.clockMs;
    }

    const emitSpokenResult = options.emitSpokenResult ?? true;
    const deferClockAdvance = options.deferClockAdvance ?? false;

    if (plan.kind === "scroll") {
      const shot = await this.client.appshot_capture(
        { request_id: `plan-scroll-${this.commandCounter + 1}`, target: this.window },
        options.signal ? { signal: options.signal } : undefined
      );
      await this.client.scroll(
        {
          observation: shot.observation,
          direction: plan.direction,
          x: plan.x,
          y: plan.y
        },
        options.signal ? { signal: options.signal } : undefined
      );
      const execMs = SYNTHETIC_LOCAL_TIMING.local_scroll_ms;
      if (!deferClockAdvance) {
        this.clockMs += execMs;
        clocks.verified_effect_ms = this.clockMs;
        this.record("daemon", "scroll_verified", clocks.verified_effect_ms, `Verified scroll:${plan.direction}`, {
          basis: session.basis,
          outcome: "verified"
        });
        if (emitSpokenResult) {
          clocks.spoken_result_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.spoken_summary_tts_delay_ms;
          this.clockMs = clocks.spoken_result_ms;
        }
      }
      return {
        outcome: "verified",
        summary: `Verified scroll ${plan.direction}.`,
        verified_step_ids: [1],
        skipped_step_ids: [],
        possible_write_step_id: null,
        cancelled: false,
        exec_ms: execMs
      };
    }

    try {
      const result = await this.proposePlan(session, plan, options.signal);
      const prop = result.propose;
      const execMs =
        plan.kind === "press"
          ? SYNTHETIC_LOCAL_TIMING.single_press_verify_ms
          : SYNTHETIC_LOCAL_TIMING.sequence_4press_verify_ms;

      if (!prop || prop.status === "refused") {
        if (!deferClockAdvance) {
          this.clockMs += execMs;
          this.record("daemon", "propose_refused", this.clockMs, `Refused (${prop?.refusal ?? "unknown"})`, {
            basis: result.basis,
            outcome: "no_effect"
          });
        }
        return {
          outcome: "no_effect",
          summary: `Daemon refused command (${prop?.refusal ?? "unknown"}); no effect applied.`,
          verified_step_ids: [],
          skipped_step_ids: prop?.skipped ?? [],
          possible_write_step_id: null,
          cancelled: false,
          exec_ms: execMs
        };
      }

      if (prop.status === "unknown") {
        if (!deferClockAdvance) {
          this.clockMs += execMs;
          this.record("daemon", "propose_unknown", this.clockMs, `Uncertain write on step ${String(prop.possible_write)}`, {
            basis: result.basis,
            outcome: "unknown_effect"
          });
        }
        return {
          outcome: "unknown_effect",
          summary: `Uncertain write on step ${String(prop.possible_write)}; re-observe window before continuing.`,
          verified_step_ids: prop.verified.map(v => v.id),
          skipped_step_ids: prop.skipped,
          possible_write_step_id: prop.possible_write ?? null,
          cancelled: false,
          exec_ms: execMs
        };
      }

      if (prop.status === "superseded" || prop.status === "cancelled") {
        const verifiedIds = prop.verified.map(v => v.id);
        const outcome: TerminalOutcomeKind = verifiedIds.length > 0 ? "partial_completion" : "no_effect";
        if (!deferClockAdvance) {
          this.clockMs += execMs;
          if (verifiedIds.length > 0) {
            clocks.verified_effect_ms = this.clockMs;
          }
          this.record(
            "daemon",
            `propose_${prop.status}`,
            this.clockMs,
            `Verified prefix [${verifiedIds.join(", ")}], skipped [${prop.skipped.join(", ")}]`,
            { basis: result.basis, outcome }
          );
        }
        return {
          outcome,
          summary:
            outcome === "partial_completion"
              ? `Partially completed: verified [${verifiedIds.join(", ")}], skipped [${prop.skipped.join(", ")}].`
              : `Cancelled before any step executed.`,
          verified_step_ids: verifiedIds,
          skipped_step_ids: prop.skipped,
          possible_write_step_id: null,
          cancelled: true,
          exec_ms: execMs
        };
      }

      const verifiedIds = prop.verified.map(v => v.id);
      if (!deferClockAdvance) {
        this.clockMs += execMs;
        clocks.verified_effect_ms = this.clockMs;
        this.record("daemon", "propose_verified", clocks.verified_effect_ms, `Verified steps [${verifiedIds.join(", ")}]`, {
          basis: result.basis,
          outcome: "verified"
        });
        if (emitSpokenResult) {
          clocks.spoken_result_ms = this.clockMs + SYNTHETIC_LOCAL_TIMING.spoken_summary_tts_delay_ms;
          this.clockMs = clocks.spoken_result_ms;
        }
      }
      return {
        outcome: "verified",
        summary: `Verified ${verifiedIds.length} step(s) [${verifiedIds.join(", ")}].`,
        verified_step_ids: verifiedIds,
        skipped_step_ids: [],
        possible_write_step_id: null,
        cancelled: false,
        exec_ms: execMs
      };
    } catch (err: unknown) {
      if (err instanceof SkyCuaError && err.code === "SKY_CUA_ACTION_OUTCOME_UNKNOWN") {
        this.record("daemon", "propose_post_write_abort_unknown", this.clockMs, "Post-write abort reported SKY_CUA_ACTION_OUTCOME_UNKNOWN", {
          outcome: "unknown_effect"
        });
        return {
          outcome: "unknown_effect",
          summary: "Aborted after wire dispatch; outcome unknown — must re-observe before continuing.",
          verified_step_ids: [],
          skipped_step_ids: [],
          possible_write_step_id: plan.kind === "press" ? plan.step.id : plan.steps[0]?.id ?? null,
          cancelled: true,
          exec_ms: 0
        };
      }
      throw err;
    }
  }

  private record(
    actor: SanitizedTranscriptEntry["actor"],
    event: string,
    atMs: number,
    detail: string,
    extra?: {
      basis?: OperatorBasis;
      representation?: RepresentationKind;
      steering_state?: SteeringRecord["state"];
      outcome?: TerminalOutcomeKind;
    }
  ): void {
    // Sanitize: never include caller_token or raw secret strings in transcript entries.
    const sanitizedDetail = detail.replace(/tok-[A-Za-z0-9_-]+/g, "[REDACTED_TOKEN]");
    this.transcriptEntries.push({
      seq: this.transcriptEntries.length + 1,
      at_ms: atMs,
      actor,
      event,
      ...(extra?.basis ? { basis: { ...extra.basis } } : {}),
      ...(extra?.representation ? { representation: extra.representation } : {}),
      ...(extra?.steering_state ? { steering_state: extra.steering_state } : {}),
      ...(extra?.outcome ? { outcome: extra.outcome } : {}),
      detail: sanitizedDetail
    });
  }

  private finishMetrics(input: {
    id: string;
    category: BenchmarkRowMetrics["category"];
    label: string;
    strategy: BenchmarkRowMetrics["strategy"];
    representation: BenchmarkRowMetrics["representation"];
    scenario: WindowScenarioKind;
    clocks: OperatorClocks;
    first_usable_response_ms: number | null;
    complete_command_ms: number | null;
    ipc_real_ms: number;
    model_calls: number;
    request_bytes: number;
    response_bytes: number;
    cached_tokens: number;
    uncached_tokens: number;
    output_tokens: number;
    cache_hits: number;
    cache_misses: number;
    image_count: number;
    cancellations: number;
    discarded_proposals: number;
    discarded_speculative_turns: number;
    discarded_speculative_tokens: number;
    discarded_speculative_latency_ms: number;
    simulated_cost_usd: number;
    outcome: TerminalOutcomeKind;
    summary: string;
    verified_step_ids: number[];
    skipped_step_ids: number[];
    possible_write_step_id: number | null;
    safety: SafetyCounters;
  }): BenchmarkRowMetrics {
    const receipt: TerminalReceipt = {
      task_id: input.id,
      outcome: input.outcome,
      summary: input.summary,
      verified_step_ids: input.verified_step_ids,
      skipped_step_ids: input.skipped_step_ids,
      possible_write_step_id: input.possible_write_step_id,
      intent_epoch: this.localIntentEpoch,
      at_ms: this.clockMs
    };
    this.receipts.push(receipt);

    return {
      id: input.id,
      category: input.category,
      label: input.label,
      strategy: input.strategy,
      representation: input.representation,
      scenario: input.scenario,
      clocks: { ...input.clocks },
      first_usable_response_ms: input.first_usable_response_ms,
      complete_command_ms: input.complete_command_ms,
      wall_ms: this.clockMs,
      ipc_real_ms: Number(input.ipc_real_ms.toFixed(2)),
      model_calls: input.model_calls,
      request_bytes: input.request_bytes,
      response_bytes: input.response_bytes,
      cached_tokens: input.cached_tokens,
      uncached_tokens: input.uncached_tokens,
      output_tokens: input.output_tokens,
      cache_hits: input.cache_hits,
      cache_misses: input.cache_misses,
      image_count: input.image_count,
      cancellations: input.cancellations,
      discarded_proposals: input.discarded_proposals,
      discarded_speculative_turns: input.discarded_speculative_turns,
      discarded_speculative_tokens: input.discarded_speculative_tokens,
      discarded_speculative_latency_ms: input.discarded_speculative_latency_ms,
      simulated_cost_usd: input.simulated_cost_usd,
      terminal_receipt_count: this.receipts.length,
      terminal_outcome: input.outcome,
      safety: { ...input.safety },
      transcript: this.transcriptEntries.map(e => ({ ...e }))
    };
  }
}
