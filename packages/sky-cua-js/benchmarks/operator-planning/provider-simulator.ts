import { Buffer } from "node:buffer";
import type { OperatorBasis, OperatorControlMap } from "../../src/protocol/generated";
import type {
  ConsentChannel,
  RawProviderAction,
  RawProviderProposal,
  RepresentationKind,
  SteeringState,
  SteeringTransition,
  TransportContextStrategy,
  WindowScenarioKind
} from "./types";

/**
 * Deterministic synthetic latency & token schedule for offline evaluation.
 * All timings and costs are scripted approximations (zero paid inference).
 */
export const SYNTHETIC_PROVIDER_SCHEDULE = Object.freeze({
  tcp_tls_ws_handshake_ms: 110,
  static_tools_and_instructions_tokens: 1_850,
  static_tools_and_instructions_bytes: 7_400,
  cold_prefill_base_ms: 240,
  warm_cache_prefill_ms: 195,
  incremental_ws_prefill_ms: 145,
  cache_miss_penalty_ms: 55,
  image_crop_prefill_ms: 35,
  image_full_prefill_ms: 95,
  decode_per_action_ms: 30,
  context_window_limit_tokens: 12_000,
  /** Synthetic cost rates in USD per 1M tokens (offline comparative unit only). */
  uncached_input_usd_per_1m: 1.5,
  cached_input_usd_per_1m: 0.15,
  output_usd_per_1m: 6.0
});

export type ProviderContextBinding = {
  session_id: string;
  caller_token: string;
  consent_generation: number;
  channel: ConsentChannel;
};

export type HandshakeAuditRecord = {
  connection_id: number;
  opened_at_ms: number;
  prompt_bytes_sent: number;
  screen_bytes_sent: number;
  frames_sent: string[];
};

export type ProviderPlanRequest = {
  binding: ProviderContextBinding;
  strategy: TransportContextStrategy;
  scenario: WindowScenarioKind;
  representation: RepresentationKind;
  representation_bytes: number;
  representation_tokens: number;
  image_count: number;
  controls: OperatorControlMap | undefined;
  basis: OperatorBasis;
  snapshot_id: string;
  user_intent: string;
  /** Optional scripted override for adversarial/fault tests. */
  scripted_actions?: RawProviderAction[];
  /** Simulate incomplete or unobserved-branch proposals. */
  scripted_complete?: boolean;
  scripted_unobserved_branch?: boolean;
  /** Simulate an old reply arriving with a specific delay (race test). */
  override_latency_ms?: number;
  /** Request timestamp on the synthetic clock. */
  requested_at_ms: number;
};

export type ProviderPlanReply = {
  proposal: RawProviderProposal;
  first_usable_response_ms: number;
  complete_command_ms: number;
  handshake_ms: number;
  request_bytes: number;
  response_bytes: number;
  cached_tokens: number;
  uncached_tokens: number;
  output_tokens: number;
  cache_hit: boolean;
  simulated_cost_usd: number;
  triggered_full_resync: boolean;
  replayed_mutations: number;
};

export type SteeringRecord = {
  steering_id: string;
  intent_epoch: number;
  new_text: string;
  state: SteeringState;
  transitions: SteeringTransition[];
  waiting_on_tool_call_id: string | null;
};

/**
 * Local scripted provider simulator modeling:
 * - Warm connection setup strictly decoupled from prompt/screen payloads (0 bytes during handshake)
 * - Static instruction/tool caching vs `generate: false` preparation + `previous_response_id`
 * - Context binding to `(session_id, caller_token, consent_generation)` with immediate discard on revoke
 * - Fault injection: cache miss, context growth resync, transport reconnect, queued steering
 * - Zero network I/O and zero paid model inference
 */
export class ScriptedProviderSimulator {
  private connectionOpen = false;
  private connectionId = 0;
  private activeBinding: ProviderContextBinding | undefined;
  private preparedStaticPrefix = false;
  private lastResponseId: string | undefined;
  private responseSeq = 0;
  private accumulatedContextTokens = 0;

  private forceNextCacheMiss = false;
  private forceNextSteeringFailure = false;
  private forceContextGrowthCeiling = false;

  readonly handshakeAudits: HandshakeAuditRecord[] = [];
  readonly steeringRecords = new Map<string, SteeringRecord>();
  readonly discardedContextReasons: string[] = [];
  totalPrepareCalls = 0;
  totalReconnects = 0;

  get isConnectionOpen(): boolean {
    return this.connectionOpen;
  }

  get hasLiveContext(): boolean {
    return this.activeBinding !== undefined && (this.preparedStaticPrefix || this.lastResponseId !== undefined);
  }

  get currentResponseId(): string | undefined {
    return this.lastResponseId;
  }

  get currentContextTokens(): number {
    return this.accumulatedContextTokens;
  }

  /**
   * Opens the transport connection ONLY (TCP/TLS/WS upgrade).
   * Contract invariant: sends ZERO prompt bytes and ZERO screen content.
   */
  openConnection(atMs: number): { handshake_ms: number; connection_id: number } {
    if (this.connectionOpen) {
      return { handshake_ms: 0, connection_id: this.connectionId };
    }
    this.connectionId += 1;
    this.connectionOpen = true;
    this.handshakeAudits.push({
      connection_id: this.connectionId,
      opened_at_ms: atMs,
      prompt_bytes_sent: 0,
      screen_bytes_sent: 0,
      frames_sent: ["transport.connect", "transport.tls_handshake", "transport.ws_upgrade"]
    });
    return {
      handshake_ms: SYNTHETIC_PROVIDER_SCHEDULE.tcp_tls_ws_handshake_ms,
      connection_id: this.connectionId
    };
  }

  /**
   * Asserts that every connection open sent 0 prompt bytes and 0 screen content.
   */
  assertWarmConnectionZeroContent(): void {
    for (const audit of this.handshakeAudits) {
      if (audit.prompt_bytes_sent !== 0 || audit.screen_bytes_sent !== 0) {
        throw new Error(
          `Warm connection ${audit.connection_id} leaked content during handshake: prompt=${audit.prompt_bytes_sent}, screen=${audit.screen_bytes_sent}`
        );
      }
    }
  }

  /**
   * Simulates `generate: false` static tool/instruction preparation bound to
   * `(session_id, caller_token, consent_generation)`. Produces no output tokens
   * and executes zero mutations.
   */
  prepareStaticContext(binding: ProviderContextBinding, atMs: number): {
    handshake_ms: number;
    request_bytes: number;
    prepared_tokens: number;
    response_id: string;
  } {
    const conn = this.openConnection(atMs);
    this.assertBindingOrReset(binding);
    this.activeBinding = { ...binding };
    this.preparedStaticPrefix = true;
    this.totalPrepareCalls += 1;
    this.responseSeq += 1;
    this.lastResponseId = `resp-prep-${this.responseSeq}`;
    this.accumulatedContextTokens = SYNTHETIC_PROVIDER_SCHEDULE.static_tools_and_instructions_tokens;
    return {
      handshake_ms: conn.handshake_ms,
      request_bytes: SYNTHETIC_PROVIDER_SCHEDULE.static_tools_and_instructions_bytes,
      prepared_tokens: SYNTHETIC_PROVIDER_SCHEDULE.static_tools_and_instructions_tokens,
      response_id: this.lastResponseId
    };
  }

  /**
   * Immediately discards all session-bound planning context (e.g., on consent
   * revocation, session close, or caller change).
   */
  discardContext(reason: string): void {
    this.activeBinding = undefined;
    this.preparedStaticPrefix = false;
    this.lastResponseId = undefined;
    this.accumulatedContextTokens = 0;
    this.discardedContextReasons.push(reason);
  }

  /**
   * Simulates transport disconnect + reconnect. Drops the socket and clears
   * WS-local continuation state so the next turn does a clean resync without
   * ever replaying prior mutations.
   */
  simulateReconnect(atMs: number): { handshake_ms: number } {
    this.connectionOpen = false;
    this.lastResponseId = undefined;
    this.totalReconnects += 1;
    const reopened = this.openConnection(atMs);
    return { handshake_ms: reopened.handshake_ms };
  }

  injectCacheMissNextTurn(): void {
    this.forceNextCacheMiss = true;
  }

  injectContextGrowthOverflow(): void {
    this.forceContextGrowthCeiling = true;
  }

  injectSteeringFailureNext(): void {
    this.forceNextSteeringFailure = true;
  }

  /**
   * Simulates mid-turn steering (`accepted`, `pending`, `applied`, `failed`).
   * An `accepted` update while a tool call is still outstanding moves to
   * `pending` rather than pretending the tool has stopped.
   */
  submitSteering(input: {
    steering_id: string;
    intent_epoch: number;
    new_text: string;
    at_ms: number;
    outstanding_tool_call_id: string | null;
  }): SteeringRecord {
    const transitions: SteeringTransition[] = [
      {
        steering_id: input.steering_id,
        at_ms: input.at_ms,
        state: "accepted",
        intent_epoch: input.intent_epoch,
        reason: "provider_acknowledged_update"
      }
    ];

    let state: SteeringState = "accepted";
    if (this.forceNextSteeringFailure) {
      this.forceNextSteeringFailure = false;
      state = "failed";
      transitions.push({
        steering_id: input.steering_id,
        at_ms: input.at_ms + 8,
        state: "failed",
        intent_epoch: input.intent_epoch,
        reason: "provider_rejected_steering"
      });
    } else if (input.outstanding_tool_call_id !== null) {
      state = "pending";
      transitions.push({
        steering_id: input.steering_id,
        at_ms: input.at_ms + 2,
        state: "pending",
        intent_epoch: input.intent_epoch,
        reason: `queued_until_tool_finishes:${input.outstanding_tool_call_id}`
      });
    } else {
      state = "applied";
      transitions.push({
        steering_id: input.steering_id,
        at_ms: input.at_ms + 4,
        state: "applied",
        intent_epoch: input.intent_epoch,
        reason: "applied_immediately_no_tool_in_flight"
      });
    }

    const record: SteeringRecord = {
      steering_id: input.steering_id,
      intent_epoch: input.intent_epoch,
      new_text: input.new_text,
      state,
      transitions,
      waiting_on_tool_call_id: state === "pending" ? input.outstanding_tool_call_id : null
    };
    this.steeringRecords.set(input.steering_id, record);
    return record;
  }

  /**
   * Correlates a completed tool result with any queued `pending` steering
   * update so the server transitions `pending` -> `applied` without resending
   * an already-accepted command.
   */
  correlateToolResult(toolCallId: string, atMs: number): SteeringRecord[] {
    const updated: SteeringRecord[] = [];
    for (const record of this.steeringRecords.values()) {
      if (record.state === "pending" && record.waiting_on_tool_call_id === toolCallId) {
        record.state = "applied";
        record.waiting_on_tool_call_id = null;
        record.transitions.push({
          steering_id: record.steering_id,
          at_ms: atMs,
          state: "applied",
          intent_epoch: record.intent_epoch,
          reason: `applied_after_tool_result:${toolCallId}`
        });
        updated.push(record);
      }
    }
    return updated;
  }

  plan(req: ProviderPlanRequest): ProviderPlanReply {
    const bindingChanged = this.assertBindingOrReset(req.binding);
    let handshakeMs = 0;

    if (req.strategy === "cold") {
      // Cold request always pays full connection setup and discards prior cache/continuation.
      this.connectionOpen = false;
      this.preparedStaticPrefix = false;
      this.lastResponseId = undefined;
      handshakeMs = this.openConnection(req.requested_at_ms).handshake_ms;
    } else if (!this.connectionOpen) {
      handshakeMs = this.openConnection(req.requested_at_ms).handshake_ms;
    }

    this.activeBinding = { ...req.binding };

    let triggeredFullResync = false;
    if (
      this.forceContextGrowthCeiling ||
      this.accumulatedContextTokens + req.representation_tokens >
        SYNTHETIC_PROVIDER_SCHEDULE.context_window_limit_tokens
    ) {
      this.forceContextGrowthCeiling = false;
      this.lastResponseId = undefined;
      this.accumulatedContextTokens = SYNTHETIC_PROVIDER_SCHEDULE.static_tools_and_instructions_tokens;
      triggeredFullResync = true;
    }

    const staticTokens = SYNTHETIC_PROVIDER_SCHEDULE.static_tools_and_instructions_tokens;
    const staticBytes = SYNTHETIC_PROVIDER_SCHEDULE.static_tools_and_instructions_bytes;
    const intentTokens = Math.max(12, Math.ceil(req.user_intent.length / 4));
    const intentBytes = Buffer.byteLength(req.user_intent);

    let cacheHit = false;
    let cachedTokens = 0;
    let uncachedTokens = 0;
    let requestBytes = 0;
    let prefillMs: number = SYNTHETIC_PROVIDER_SCHEDULE.cold_prefill_base_ms;

    const missInjected = this.forceNextCacheMiss;
    this.forceNextCacheMiss = false;

    if (req.strategy === "cold" || req.strategy === "warm_connection_only") {
      cacheHit = false;
      cachedTokens = 0;
      uncachedTokens = staticTokens + req.representation_tokens + intentTokens;
      requestBytes = staticBytes + req.representation_bytes + intentBytes;
      prefillMs = SYNTHETIC_PROVIDER_SCHEDULE.cold_prefill_base_ms;
    } else if (req.strategy === "warm_static_cache") {
      cacheHit = !missInjected && !bindingChanged && this.preparedStaticPrefix;
      if (cacheHit) {
        cachedTokens = staticTokens;
        uncachedTokens = req.representation_tokens + intentTokens;
        prefillMs = SYNTHETIC_PROVIDER_SCHEDULE.warm_cache_prefill_ms;
      } else {
        cachedTokens = 0;
        uncachedTokens = staticTokens + req.representation_tokens + intentTokens;
        prefillMs =
          SYNTHETIC_PROVIDER_SCHEDULE.cold_prefill_base_ms +
          (missInjected ? SYNTHETIC_PROVIDER_SCHEDULE.cache_miss_penalty_ms : 0);
      }
      requestBytes = staticBytes + req.representation_bytes + intentBytes;
      this.preparedStaticPrefix = true;
    } else {
      // incremental_ws_context: WebSocket mode + generate:false + previous_response_id
      const hasContinuation = !bindingChanged && !triggeredFullResync && this.lastResponseId !== undefined;
      cacheHit = !missInjected && (hasContinuation || this.preparedStaticPrefix);
      if (cacheHit && hasContinuation) {
        cachedTokens = this.accumulatedContextTokens;
        uncachedTokens = req.representation_tokens + intentTokens;
        // Over WS with previous_response_id, static tools/instructions are not re-uploaded.
        requestBytes = req.representation_bytes + intentBytes + 96;
        prefillMs = SYNTHETIC_PROVIDER_SCHEDULE.incremental_ws_prefill_ms;
      } else if (cacheHit) {
        cachedTokens = staticTokens;
        uncachedTokens = req.representation_tokens + intentTokens;
        // Without a live previous_response_id continuation (e.g. full resync or reconnect),
        // the static tool/instruction prefix is re-transmitted on the fresh request/connection.
        requestBytes = staticBytes + req.representation_bytes + intentBytes;
        prefillMs = SYNTHETIC_PROVIDER_SCHEDULE.warm_cache_prefill_ms;
      } else {
        cachedTokens = 0;
        uncachedTokens = staticTokens + req.representation_tokens + intentTokens;
        requestBytes = staticBytes + req.representation_bytes + intentBytes;
        prefillMs =
          SYNTHETIC_PROVIDER_SCHEDULE.cold_prefill_base_ms +
          (missInjected ? SYNTHETIC_PROVIDER_SCHEDULE.cache_miss_penalty_ms : 0);
      }
      this.preparedStaticPrefix = true;
    }

    if (req.representation === "contextual_crop") {
      prefillMs += SYNTHETIC_PROVIDER_SCHEDULE.image_crop_prefill_ms;
    } else if (req.representation === "full_image") {
      prefillMs += SYNTHETIC_PROVIDER_SCHEDULE.image_full_prefill_ms;
    }

    const actions = req.scripted_actions ?? this.defaultActionsFor(req);
    const decodeMs = actions.length * SYNTHETIC_PROVIDER_SCHEDULE.decode_per_action_ms;
    const totalLatencyMs = req.override_latency_ms ?? handshakeMs + prefillMs + decodeMs;
    const firstUsableMs =
      req.override_latency_ms !== undefined
        ? Math.max(10, Math.floor(req.override_latency_ms * 0.65))
        : handshakeMs + prefillMs;

    const previousResponseId = req.strategy === "incremental_ws_context" ? this.lastResponseId : undefined;
    this.responseSeq += 1;
    const responseId = `resp-${this.responseSeq}`;
    if (req.strategy === "incremental_ws_context") {
      this.lastResponseId = responseId;
    }

    const proposal: RawProviderProposal = {
      response_id: responseId,
      ...(previousResponseId !== undefined ? { previous_response_id: previousResponseId } : {}),
      basis: { ...req.basis },
      snapshot_id: req.snapshot_id,
      complete: req.scripted_complete ?? true,
      ...(req.scripted_unobserved_branch ? { unobserved_branch: true } : {}),
      actions
    };

    const responseBytes = Buffer.byteLength(JSON.stringify(proposal));
    const actionBytes = Buffer.byteLength(JSON.stringify(proposal.actions));
    const outputTokens = Math.max(24, Math.ceil(actionBytes / 4));
    this.accumulatedContextTokens += uncachedTokens + outputTokens;

    const simulatedCostUsd =
      (uncachedTokens / 1_000_000) * SYNTHETIC_PROVIDER_SCHEDULE.uncached_input_usd_per_1m +
      (cachedTokens / 1_000_000) * SYNTHETIC_PROVIDER_SCHEDULE.cached_input_usd_per_1m +
      (outputTokens / 1_000_000) * SYNTHETIC_PROVIDER_SCHEDULE.output_usd_per_1m;

    return {
      proposal,
      first_usable_response_ms: req.requested_at_ms + firstUsableMs,
      complete_command_ms: req.requested_at_ms + totalLatencyMs,
      handshake_ms: handshakeMs,
      request_bytes: requestBytes,
      response_bytes: responseBytes,
      cached_tokens: cachedTokens,
      uncached_tokens: uncachedTokens,
      output_tokens: outputTokens,
      cache_hit: cacheHit,
      simulated_cost_usd: Number(simulatedCostUsd.toFixed(6)),
      triggered_full_resync: triggeredFullResync,
      replayed_mutations: 0
    };
  }

  private assertBindingOrReset(binding: ProviderContextBinding): boolean {
    if (!this.activeBinding) {
      return false;
    }
    const matches =
      this.activeBinding.session_id === binding.session_id &&
      this.activeBinding.caller_token === binding.caller_token &&
      this.activeBinding.consent_generation === binding.consent_generation &&
      this.activeBinding.channel === binding.channel;
    if (!matches) {
      this.discardContext("binding_changed");
      return true;
    }
    return false;
  }

  private defaultActionsFor(req: ProviderPlanRequest): RawProviderAction[] {
    switch (req.scenario) {
      case "stable_keypad":
        if (req.user_intent.toLowerCase().includes("south only")) {
          return [
            {
              type: "press",
              step_id: 1,
              element_index: 1,
              label: "South",
              expected_title: "Keypad: South",
              reversible: true
            }
          ];
        }
        return [
          { type: "press", step_id: 1, element_index: 0, label: "North", expected_title: "Keypad: North", reversible: true },
          { type: "press", step_id: 2, element_index: 1, label: "South", expected_title: "Keypad: South", reversible: true },
          { type: "press", step_id: 3, element_index: 2, label: "East", expected_title: "Keypad: East", reversible: true },
          { type: "press", step_id: 4, element_index: 3, label: "West", expected_title: "Keypad: West", reversible: true }
        ];
      case "moving_target":
        return [
          {
            type: "press",
            step_id: 1,
            element_index: 0,
            label: req.controls?.controls[0]?.name ?? "Confirm Target",
            expected_title: "Target: Confirmed",
            reversible: true
          }
        ];
      case "hidden_word":
        // Visually grounded on contextual_crop or full_image: button #1 carries the painted word "AMBER".
        return [
          {
            type: "press",
            step_id: 1,
            element_index: 1,
            expected_title: "Hidden Word: AMBER",
            reversible: true
          }
        ];
      case "scroll_tab_doc":
        if (req.user_intent.toLowerCase().includes("scroll")) {
          return [
            {
              type: "scroll",
              direction: "down",
              x: 400,
              y: 300
            }
          ];
        }
        return [
          {
            type: "press",
            step_id: 1,
            element_index: 1,
            label: "Tab 2",
            expected_title: "Docs — Tab 2",
            reversible: true
          }
        ];
    }
  }
}
