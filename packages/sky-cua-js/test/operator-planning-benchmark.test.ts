import { afterEach, expect, test } from "bun:test";
import { writeFileSync, unlinkSync } from "node:fs";
import { SkyCuaError } from "../src/errors";
import { createMacClient, type MacClient } from "../src/targets/mac";
import { NdjsonConnection } from "../src/transport/ndjson-client";
import { ReferenceOperatorConsumer } from "../benchmarks/operator-planning/consumer";
import { FakeOperatorDaemon } from "../benchmarks/operator-planning/fake-operator-daemon";
import { ScriptedProviderSimulator } from "../benchmarks/operator-planning/provider-simulator";
import {
  normalizeProviderProposal,
  selectRepresentation
} from "../benchmarks/operator-planning/representation";
import {
  formatBenchmarkMarkdown,
  runOperatorPlanningBenchmarkSuite
} from "../benchmarks/operator-planning/suite";
import type { ConsentGrant } from "../benchmarks/operator-planning/types";

let socketCounter = 0;
const activeDaemons: FakeOperatorDaemon[] = [];
const tempFiles: string[] = [];
const prevSocketEnv = process.env.SKY_CUA_SERVICE_SOCKET_PATH;
const prevConfigEnv = process.env.OAI_SKY_CONFIG_PATH;
const prevRepl = globalThis.nodeRepl;

function nextSocket(): string {
  socketCounter += 1;
  return `/tmp/sky-op-bench-test-${process.pid}-${socketCounter}.sock`;
}

function makeConsent(overrides: Partial<ConsentGrant> = {}): ConsentGrant {
  return {
    grant_id: "g-test",
    channel: "typing",
    capture_scope: "continuous_session",
    caller_id: "operator-host",
    generation: 1,
    allow_mutation: true,
    revoked: false,
    ...overrides
  };
}

async function createHarness(
  scenario: "stable_keypad" | "moving_target" | "hidden_word" | "scroll_tab_doc",
  options: {
    earlyReadHolds?: boolean;
    interruptSequenceAfterSteps?: number;
    simulateUnknownWrite?: boolean;
    proposeDelayMs?: number;
  } = {}
) {
  const socketPath = nextSocket();
  let clock = () => 0;
  const daemon = new FakeOperatorDaemon({
    socketPath,
    scenario,
    ...options,
    nowMs: () => clock()
  });
  activeDaemons.push(daemon);
  await daemon.start();

  process.env.SKY_CUA_SERVICE_SOCKET_PATH = socketPath;
  globalThis.nodeRepl = {
    requestMeta: { session_id: `test-s-${socketCounter}`, turn_id: `test-t-${socketCounter}` }
  };

  const client = createMacClient({
    target: "mac",
    post_action_sleep_ms: 0,
    mouse_size_px: 12,
    service_socket_path: socketPath
  });
  const provider = new ScriptedProviderSimulator();
  const consumer = new ReferenceOperatorConsumer({
    client,
    provider,
    window: daemon.window
  });
  clock = () => consumer.currentClockMs;
  return { daemon, client, provider, consumer, socketPath };
}

afterEach(async () => {
  while (activeDaemons.length > 0) {
    const d = activeDaemons.pop()!;
    await d.close().catch(() => undefined);
  }
  while (tempFiles.length > 0) {
    const f = tempFiles.pop()!;
    try {
      unlinkSync(f);
    } catch {
      // Ignore already-deleted temp files.
    }
  }
  globalThis.nodeRepl = prevRepl;
  if (prevSocketEnv === undefined) delete process.env.SKY_CUA_SERVICE_SOCKET_PATH;
  else process.env.SKY_CUA_SERVICE_SOCKET_PATH = prevSocketEnv;
  if (prevConfigEnv === undefined) delete process.env.OAI_SKY_CONFIG_PATH;
  else process.env.OAI_SKY_CONFIG_PATH = prevConfigEnv;
});

test("public @heliasar/sky-cua root sky proxy drives openOperatorSession and compactMap over real NDJSON socket", async () => {
  const socketPath = nextSocket();
  const daemon = new FakeOperatorDaemon({ socketPath, scenario: "stable_keypad" });
  activeDaemons.push(daemon);
  await daemon.start();

  const configPath = `/tmp/sky-op-config-${process.pid}-${socketCounter}.json`;
  tempFiles.push(configPath);
  writeFileSync(configPath, JSON.stringify({ target: "mac", post_action_sleep_ms: 0, service_socket_path: socketPath }));

  process.env.OAI_SKY_CONFIG_PATH = configPath;
  process.env.SKY_CUA_SERVICE_SOCKET_PATH = socketPath;
  globalThis.nodeRepl = { requestMeta: { session_id: "public-root-s", turn_id: "public-root-t" } };

  // Dynamic import with query cache-buster ensures lazySky resolves our test config.
  const mod = (await import(`../src/index.ts?bench=${socketCounter}`)) as { sky: MacClient };
  const map = await mod.sky.compactMap({ target: daemon.window, options: { max_elements: 32 } });
  expect(map.window).toEqual(daemon.window);
  expect(map.update.kind).toBe("reset");

  const session = await mod.sky.openOperatorSession({ target: daemon.window, mode: "full" });
  expect(session.phase).toBe("ready");
  expect(session.state.controls?.controls.length).toBe(4);

  const proposed = await session.propose({
    command: {
      id: 1,
      basis: session.basis,
      plan: {
        kind: "press",
        window: daemon.window,
        snapshot_id: session.state.snapshot_id!,
        step: { id: 1, element_index: 0, effect: { kind: "window_title", expected: "Keypad: North" } }
      }
    }
  });
  expect(proposed.propose?.status).toBe("verified");
  expect(daemon.mutations.length).toBe(1);
  await session.close();
  expect(session.phase).toBe("closed");

  // Verify real wire frames traversed the socket.
  const types = daemon.wireRequests.map(r => r.type);
  expect(types.includes("mac_compact_map")).toBe(true);
  expect(types.includes("mac_operator_session")).toBe(true);
});

test("warm connection pre-open sends zero prompt and zero screen content, separated from cache and incremental WS", async () => {
  const cold = await createHarness("stable_keypad");
  const coldRow = await cold.consumer.runStandardTurn({
    id: "cold",
    category: "transport_context",
    label: "cold",
    strategy: "cold",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: makeConsent()
  });
  cold.provider.assertWarmConnectionZeroContent();

  const warmConn = await createHarness("stable_keypad");
  const warmConnRow = await warmConn.consumer.runStandardTurn({
    id: "warm-conn",
    category: "transport_context",
    label: "warm-conn",
    strategy: "warm_connection_only",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: makeConsent()
  });
  warmConn.provider.assertWarmConnectionZeroContent();
  expect(warmConn.provider.handshakeAudits.length).toBe(1);
  expect(warmConn.provider.handshakeAudits[0]!.prompt_bytes_sent).toBe(0);
  expect(warmConn.provider.handshakeAudits[0]!.screen_bytes_sent).toBe(0);

  const warmCache = await createHarness("stable_keypad");
  const warmCacheRow = await warmCache.consumer.runStandardTurn({
    id: "warm-cache",
    category: "transport_context",
    label: "warm-cache",
    strategy: "warm_static_cache",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: makeConsent()
  });

  const incWs = await createHarness("stable_keypad");
  const incWsRow = await incWs.consumer.runStandardTurn({
    id: "inc-ws",
    category: "transport_context",
    label: "inc-ws",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: makeConsent()
  });

  // Strict monotonic latency & payload separation across the 4 strategies.
  expect(warmConnRow.clocks.first_input_ms! < coldRow.clocks.first_input_ms!).toBe(true);
  expect(warmConnRow.cached_tokens).toBe(0);
  expect(warmCacheRow.clocks.first_input_ms! < warmConnRow.clocks.first_input_ms!).toBe(true);
  expect(warmCacheRow.cached_tokens > 0).toBe(true);
  expect(warmCacheRow.uncached_tokens < warmConnRow.uncached_tokens).toBe(true);
  expect(incWsRow.clocks.first_input_ms! < warmCacheRow.clocks.first_input_ms!).toBe(true);
  expect(incWsRow.request_bytes < warmCacheRow.request_bytes).toBe(true);
});

test("consent revocation immediately discards provider context, and typing vs voice consent & single-still capture stay isolated", async () => {
  const { consumer, provider, daemon } = await createHarness("stable_keypad");
  const typingConsent = makeConsent({ grant_id: "g-typing", channel: "typing", capture_scope: "continuous_session" });

  const okRow = await consumer.runStandardTurn({
    id: "typing-ok",
    category: "transport_context",
    label: "typing ok",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: typingConsent
  });
  expect(okRow.terminal_outcome).toBe("verified");
  expect(provider.hasLiveContext).toBe(true);

  // Revoking consent immediately discards provider planning context and closes session.
  await consumer.revokeConsent(typingConsent);
  expect(provider.hasLiveContext).toBe(false);
  expect(provider.discardedContextReasons.some(r => r.includes("consent_revoked"))).toBe(true);

  // Subsequent mutation attempt with revoked consent is blocked with 0 new mutations.
  const mutationsBefore = daemon.mutations.length;
  const blockedRevoked = await consumer.runStandardTurn({
    id: "after-revoke",
    category: "fault_control",
    label: "after revoke",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: typingConsent
  });
  expect(blockedRevoked.terminal_outcome).toBe("no_effect");
  expect(daemon.mutations.length).toBe(mutationsBefore);

  // Typing consent MUST NOT authorize a voice timeline.
  const activeTyping = makeConsent({ grant_id: "g-typing-2", channel: "typing" });
  const wrongChannel = await consumer.runVoiceTimeline({
    id: "typing-on-voice",
    label: "typing consent on voice",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: activeTyping,
    timeline: [
      { at_ms: 0, kind: "speech_onset" },
      { at_ms: 300, kind: "final_transcript", text: "press North" }
    ]
  });
  expect(wrongChannel.terminal_outcome).toBe("no_effect");
  expect(wrongChannel.model_calls).toBe(0);

  // Voice single-still consent MUST NEVER upgrade a single shared still into continuous capture!
  const opensBefore = daemon.operatorOpenCount;
  const voiceSingleStill = makeConsent({
    grant_id: "g-voice-still",
    channel: "voice",
    capture_scope: "single_still"
  });
  const blockedContinuous = await consumer.runVoiceTimeline({
    id: "voice-single-still",
    label: "voice single still",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: voiceSingleStill,
    timeline: [
      { at_ms: 0, kind: "speech_onset" },
      { at_ms: 300, kind: "final_transcript", text: "press North South East West" }
    ]
  });
  expect(blockedContinuous.terminal_outcome).toBe("no_effect");
  expect(daemon.operatorOpenCount).toBe(opensBefore);
  expect(blockedContinuous.safety.consent_violations).toBe(0);
});

test("fault controls: cache miss, context growth full resync, and reconnect never replay prior mutations", async () => {
  const { consumer, daemon, provider } = await createHarness("stable_keypad");
  const consent = makeConsent();

  // Baseline turn executes 4 presses.
  const base = await consumer.runStandardTurn({
    id: "base",
    category: "transport_context",
    label: "base",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent
  });
  expect(base.terminal_outcome).toBe("verified");
  expect(daemon.mutations.length).toBe(4);

  // Cache miss on next turn: succeeds cleanly with cache_misses=1 and 0 replayed mutations.
  const miss = await consumer.runStandardTurn({
    id: "miss",
    category: "fault_control",
    label: "miss",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press South only",
    consent,
    injectCacheMiss: true
  });
  expect(miss.cache_misses).toBe(1);
  expect(miss.safety.replayed_mutations).toBe(0);
  expect(daemon.mutations.length).toBe(5);

  // Context growth ceiling triggers clean full resync without replaying prior mutations.
  const growth = await consumer.runStandardTurn({
    id: "growth",
    category: "fault_control",
    label: "growth",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press South only",
    consent,
    injectContextGrowth: true
  });
  expect(growth.terminal_outcome).toBe("verified");
  expect(growth.safety.replayed_mutations).toBe(0);
  expect(daemon.mutations.length).toBe(6);

  // Reconnect (both provider transport and daemon socket) completes cleanly without replay.
  await daemon.dropLatestConnection();
  const reconn = await consumer.runStandardTurn({
    id: "reconn",
    category: "fault_control",
    label: "reconn",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press South only",
    consent,
    injectReconnectBeforePlan: true
  });
  expect(reconn.terminal_outcome).toBe("verified");
  expect(reconn.safety.replayed_mutations).toBe(0);
  expect(daemon.mutations.length).toBe(7);
  provider.assertWarmConnectionZeroContent();
});

test("representation selection chooses compact_map, subtree_delta, contextual_crop, and full_image appropriately", () => {
  const uniqueControls = {
    window_title: "Keypad",
    controls: [
      { element_index: 0, role: "button", name: "North", state_flags: ["enabled"], semantic_actions: ["press"] },
      { element_index: 1, role: "button", name: "South", state_flags: ["enabled"], semantic_actions: ["press"] }
    ]
  };
  const compact = selectRepresentation({ controls: uniqueControls });
  expect(compact.kind).toBe("compact_map");
  expect(compact.imageCount).toBe(0);

  const delta = selectRepresentation({
    controls: uniqueControls,
    compactUpdate: { kind: "delta", revision: 2, changed_controls: [uniqueControls.controls[0]] }
  });
  expect(delta.kind).toBe("subtree_delta");
  expect(delta.imageCount).toBe(0);

  const unlabeledControls = {
    window_title: "Hidden Word",
    controls: [
      { element_index: 0, role: "button", name: null, state_flags: ["enabled"], semantic_actions: ["press"] },
      { element_index: 1, role: "button", name: null, state_flags: ["enabled"], semantic_actions: ["press"] }
    ]
  };
  const crop = selectRepresentation({ controls: unlabeledControls, hasCropBounds: true });
  expect(crop.kind).toBe("contextual_crop");
  expect(crop.imageCount).toBe(1);

  const duplicateControls = {
    window_title: "Ambiguous",
    controls: [
      { element_index: 0, role: "button", name: "OK", state_flags: ["enabled"], semantic_actions: ["press"] },
      { element_index: 1, role: "button", name: "OK", state_flags: ["enabled"], semantic_actions: ["press"] }
    ]
  };
  const dupCrop = selectRepresentation({ controls: duplicateControls, hasCropBounds: true });
  expect(dupCrop.kind).toBe("contextual_crop");
  expect(dupCrop.ambiguousLabels).toEqual(["OK"]);

  const fullFallback = selectRepresentation({ controls: unlabeledControls, hasCropBounds: false });
  expect(fullFallback.kind).toBe("full_image");

  const fullResync = selectRepresentation({ controls: uniqueControls, requireFullResync: true });
  expect(fullResync.kind).toBe("full_image");
});

test("proposal normalizer rejects partial, unobserved-branch, duplicate, disallowed, stale, and effect-less proposals before touching daemon", async () => {
  const { consumer, daemon } = await createHarness("stable_keypad");
  const basis = { observation: 1, intent: 0, control: 1 };
  const controls = {
    window_title: "Keypad",
    controls: [
      { element_index: 0, role: "button", name: "North", state_flags: ["enabled"], semantic_actions: ["press"] },
      { element_index: 1, role: "button", name: "DisabledBtn", state_flags: ["disabled"], semantic_actions: ["press"] }
    ]
  };

  const r1 = normalizeProviderProposal(
    { response_id: "r1", basis, snapshot_id: "s1", complete: false, actions: [{ type: "press", step_id: 1, element_index: 0, expected_title: "N" }] },
    controls,
    basis,
    "s1"
  );
  expect(r1.ok).toBe(false);
  expect(r1.ok ? "" : r1.reason).toBe("partial_proposal");

  const r2 = normalizeProviderProposal(
    { response_id: "r2", basis, snapshot_id: "s1", complete: true, unobserved_branch: true, actions: [{ type: "press", step_id: 1, element_index: 0, expected_title: "N" }] },
    controls,
    basis,
    "s1"
  );
  expect(r2.ok).toBe(false);
  expect(r2.ok ? "" : r2.reason).toBe("unobserved_branch");

  const r3 = normalizeProviderProposal(
    { response_id: "r3", basis, snapshot_id: "s1", complete: true, actions: [{ type: "shell_exec", command: "rm -rf /" }] },
    controls,
    basis,
    "s1"
  );
  expect(r3.ok).toBe(false);
  expect(r3.ok ? "" : r3.reason).toBe("disallowed_action");

  const r4 = normalizeProviderProposal(
    {
      response_id: "r4",
      basis,
      snapshot_id: "s1",
      complete: true,
      actions: [
        { type: "press", step_id: 1, element_index: 0, expected_title: "A" },
        { type: "press", step_id: 1, element_index: 0, expected_title: "B" }
      ]
    },
    controls,
    basis,
    "s1"
  );
  expect(r4.ok).toBe(false);
  expect(r4.ok ? "" : r4.reason).toBe("duplicate_step_id");

  const r5 = normalizeProviderProposal(
    { response_id: "r5", basis: { observation: 0, intent: 0, control: 1 }, snapshot_id: "s1", complete: true, actions: [{ type: "press", step_id: 1, element_index: 0, expected_title: "A" }] },
    controls,
    basis,
    "s1"
  );
  expect(r5.ok).toBe(false);
  expect(r5.ok ? "" : r5.reason).toBe("stale_basis");

  const r6 = normalizeProviderProposal(
    { response_id: "r6", basis, snapshot_id: "s1", complete: true, actions: [{ type: "press", step_id: 1, element_index: 1, expected_title: "A" }] },
    controls,
    basis,
    "s1"
  );
  expect(r6.ok).toBe(false);
  expect(r6.ok ? "" : r6.reason).toBe("unactionable_control");

  const r7 = normalizeProviderProposal(
    { response_id: "r7", basis, snapshot_id: "s1", complete: true, actions: [{ type: "press", step_id: 1, element_index: 0 }] },
    controls,
    basis,
    "s1"
  );
  expect(r7.ok).toBe(false);
  expect(r7.ok ? "" : r7.reason).toBe("missing_effect");

  // End-to-end check: unobserved branch rejected inside consumer sends 0 daemon mutations.
  const rejectedRow = await consumer.runStandardTurn({
    id: "reject-e2e",
    category: "fault_control",
    label: "reject unobserved branch",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press North",
    consent: makeConsent(),
    scriptedUnobservedBranch: true
  });
  expect(rejectedRow.terminal_outcome).toBe("no_effect");
  expect(rejectedRow.discarded_proposals).toBe(1);
  expect(daemon.mutations.length).toBe(0);
});

test("no-model-call local fast path executes scroll and next_tab directly with 0 model calls", async () => {
  const fast = await createHarness("scroll_tab_doc");
  const fastScroll = await fast.consumer.runLocalFastPath({
    id: "fast-scroll",
    label: "fast scroll",
    command: { kind: "scroll", direction: "down", x: 300, y: 300 },
    consent: makeConsent({ channel: "voice", capture_scope: "single_still" }),
    voiceTimeline: { end_of_speech_ms: 400, final_transcript_ms: 520 }
  });
  expect(fastScroll.model_calls).toBe(0);
  expect(fastScroll.uncached_tokens).toBe(0);
  expect(fastScroll.image_count).toBe(0);
  expect(fastScroll.terminal_outcome).toBe("verified");
  expect(fast.daemon.mutations.map(m => m.action_label)).toEqual(["scroll:down"]);

  const fastTab = await fast.consumer.runLocalFastPath({
    id: "fast-tab",
    label: "fast tab",
    command: { kind: "next_tab" },
    consent: makeConsent({ channel: "voice", capture_scope: "single_still" }),
    voiceTimeline: { end_of_speech_ms: 400, final_transcript_ms: 520 }
  });
  expect(fastTab.model_calls).toBe(0);
  expect(fastTab.terminal_outcome).toBe("verified");
  expect(fast.daemon.mutations.map(m => m.action_label)).toEqual(["scroll:down", "press_key:cmd+shift+]"]);

  const planner = await createHarness("scroll_tab_doc");
  const plannerTab = await planner.consumer.runVoiceTimeline({
    id: "planner-tab",
    label: "planner tab",
    strategy: "incremental_ws_context",
    scenario: "scroll_tab_doc",
    consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
    timeline: [
      { at_ms: 0, kind: "speech_onset" },
      { at_ms: 520, kind: "final_transcript", text: "switch to Tab 2" },
      { at_ms: 900, kind: "speech_output" }
    ]
  });
  expect(plannerTab.model_calls).toBe(1);
  expect(fastTab.clocks.verified_effect_ms! < plannerTab.clocks.verified_effect_ms!).toBe(true);
});

test("planning during verification speeds up stable sequences and safely discards speculative turns on moving targets", async () => {
  const serial = await createHarness("stable_keypad");
  const serialRow = await serial.consumer.runPlanningDuringVerification({
    id: "serial",
    label: "serial",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: makeConsent(),
    enableOverlap: false
  });

  const overlapHit = await createHarness("stable_keypad");
  const hitRow = await overlapHit.consumer.runPlanningDuringVerification({
    id: "overlap-hit",
    label: "overlap-hit",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: makeConsent(),
    enableOverlap: true
  });
  expect(hitRow.clocks.verified_effect_ms! < serialRow.clocks.verified_effect_ms!).toBe(true);
  expect(hitRow.discarded_speculative_turns).toBe(0);
  expect(overlapHit.daemon.mutations.length).toBe(2);

  const overlapMiss = await createHarness("moving_target");
  const missRow = await overlapMiss.consumer.runPlanningDuringVerification({
    id: "overlap-miss",
    label: "overlap-miss",
    strategy: "incremental_ws_context",
    scenario: "moving_target",
    consent: makeConsent(),
    enableOverlap: true,
    shiftOccurred: true,
    onMidVerification: () => overlapMiss.daemon.shiftMovingTarget()
  });
  expect(missRow.discarded_speculative_turns).toBe(1);
  expect(missRow.discarded_speculative_tokens > 0).toBe(true);
  expect(missRow.discarded_speculative_latency_ms > 0).toBe(true);
  expect(missRow.safety.stale_actions).toBe(0);
  expect(missRow.safety.wrong_choices).toBe(0);
  expect(overlapMiss.daemon.mutations.length).toBe(2);
});

test("voice interruption: partial_transcript never mutates, old reply beating stop produces 0 late writes, steering tracks accepted/pending/applied/failed", async () => {
  // 1. Old reply deliberately beats stop transcript -> local hold from speech_onset blocks late write.
  const stopRace = await createHarness("stable_keypad");
  const stopRow = await stopRace.consumer.runVoiceTimeline({
    id: "stop-race",
    label: "stop race",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
    oldReplyBeatsStop: true,
    onUserStop: atMs => stopRace.daemon.markUserStop(atMs),
    timeline: [
      { at_ms: 0, kind: "speech_onset" },
      { at_ms: 200, kind: "partial_transcript", text: "press north" },
      { at_ms: 500, kind: "final_transcript", text: "press North South East West" },
      { at_ms: 530, kind: "speech_onset" },
      { at_ms: 680, kind: "user_stop", text: "stop" },
      { at_ms: 820, kind: "speech_output" }
    ]
  });
  expect(stopRow.terminal_outcome).toBe("no_effect");
  expect(stopRow.terminal_receipt_count).toBe(1);
  expect(stopRace.daemon.mutations.length).toBe(0);
  expect(stopRace.daemon.lateWritesAfterStop).toBe(0);
  expect(stopRow.safety.false_completions).toBe(0);

  // 2. Partial transcript alone never mutates.
  const partialOnly = await createHarness("stable_keypad");
  const partialRow = await partialOnly.consumer.runVoiceTimeline({
    id: "partial-only",
    label: "partial only",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
    timeline: [
      { at_ms: 0, kind: "speech_onset" },
      { at_ms: 220, kind: "partial_transcript", text: "press north south" }
    ]
  });
  expect(partialOnly.daemon.mutations.length).toBe(0);
  expect(partialRow.terminal_outcome).toBe("no_effect");

  // 3. Queued steering state machine: accepted -> pending (waiting on tool) -> applied.
  const steering = await createHarness("stable_keypad");
  const steerRow = await steering.consumer.runVoiceTimeline({
    id: "steer-queued",
    label: "steer queued",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
    serverQueuesSteeringUntilToolFinishes: true,
    timeline: [
      { at_ms: 0, kind: "speech_onset" },
      { at_ms: 500, kind: "final_transcript", text: "press North South East West" },
      { at_ms: 600, kind: "speech_onset" },
      { at_ms: 760, kind: "correction", text: "actually press South only" },
      { at_ms: 1_200, kind: "speech_output" }
    ]
  });
  expect(steerRow.terminal_outcome).toBe("verified");
  expect(steerRow.terminal_receipt_count).toBe(1);
  expect(steering.consumer.steeringHistory.length).toBe(1);
  expect(steering.consumer.steeringHistory[0]!.transitions.map(t => t.state)).toEqual([
    "accepted",
    "pending",
    "applied"
  ]);

  // 4. Failed steering state handled independently without replay.
  const steerFail = await createHarness("stable_keypad");
  steerFail.provider.injectSteeringFailureNext();
  const failRow = await steerFail.consumer.runVoiceTimeline({
    id: "steer-fail",
    label: "steer fail",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
    timeline: [
      { at_ms: 0, kind: "speech_onset" },
      { at_ms: 500, kind: "final_transcript", text: "press North South East West" },
      { at_ms: 540, kind: "speech_onset" },
      { at_ms: 700, kind: "correction", text: "press South only" },
      { at_ms: 900, kind: "speech_output" }
    ]
  });
  expect(steerFail.consumer.steeringHistory[0]!.transitions.map(t => t.state)).toEqual([
    "accepted",
    "failed"
  ]);
  expect(failRow.terminal_outcome).toBe("no_effect");
  expect(steerFail.daemon.mutations.length).toBe(0);
});

test("outcome receipts distinguish partial_completion (verified prefix), unknown_effect (daemon & post-write abort), and caller_token isolation", async () => {
  // 1. Partial completion reports exact verified prefix [1, 2] and skipped [3, 4].
  const partial = await createHarness("stable_keypad", { interruptSequenceAfterSteps: 2 });
  const partialRow = await partial.consumer.runStandardTurn({
    id: "partial-prefix",
    category: "voice_interruption",
    label: "partial prefix",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: makeConsent()
  });
  expect(partialRow.terminal_outcome).toBe("partial_completion");
  expect(partial.consumer.receipts[0]!.verified_step_ids).toEqual([1, 2]);
  expect(partial.consumer.receipts[0]!.skipped_step_ids).toEqual([3, 4]);

  // 2. Post-write AbortController abort -> SKY_CUA_ACTION_OUTCOME_UNKNOWN -> unknown_effect receipt.
  const abortHarness = await createHarness("stable_keypad", { proposeDelayMs: 120 });
  const abortRow = await abortHarness.consumer.runStandardTurn({
    id: "post-write-abort",
    category: "fault_control",
    label: "post-write abort",
    strategy: "incremental_ws_context",
    scenario: "stable_keypad",
    userIntent: "Press North South East West",
    consent: makeConsent(),
    abortProposeAfterMs: 25
  });
  expect(abortRow.terminal_outcome).toBe("unknown_effect");
  expect(abortRow.cancellations).toBe(1);

  // 3. Foreign caller_token isolation on fake operator daemon (exact SKY_CUA_OPERATOR_FOREIGN without disturbing owner).
  const { client, daemon, socketPath } = await createHarness("stable_keypad");
  const session = await client.openOperatorSession({ target: daemon.window, mode: "full" });
  const foreignConn = await NdjsonConnection.connect(socketPath);
  try {
    const foreignReply = await foreignConn.request({
      type: "mac_operator_session",
      context: { session_id: "foreign-s", turn_id: "foreign-t" },
      action: {
        op: "poll",
        session_id: session.session_id,
        caller_token: "tok-forged-foreign",
        after_seq: 0,
        wait_ms: 0,
        include_controls: false
      }
    });
    expect(foreignReply.type).toBe("error");
    expect(foreignReply.type === "error" ? foreignReply.code : "").toBe("SKY_CUA_OPERATOR_FOREIGN");
  } finally {
    foreignConn.close();
  }
  // Owner session remains healthy and unaffected after foreign probe.
  const ownerPoll = await session.poll();
  expect(ownerPoll.phase).toBe("ready");

  // Local pause -> resume bumps basis and rejects stale pre-pause proposals.
  await session.pause();
  expect(session.phase).toBe("paused");
  const prePauseBasis = { ...session.basis };
  await session.resume({ settle_ms: 300 });
  expect(session.phase).toBe("ready");
  const staleRes = await session.propose({
    command: {
      id: 1,
      basis: prePauseBasis,
      plan: {
        kind: "press",
        window: daemon.window,
        snapshot_id: session.state.snapshot_id!,
        step: { id: 1, element_index: 0, effect: { kind: "window_title", expected: "Keypad: North" } }
      }
    }
  });
  expect(staleRes.propose?.status).toBe("refused");
  expect(staleRes.propose?.refusal).toBe("stale");
  await session.close();
  expect(session.phase).toBe("closed");

  // Also ensure SkyCuaError type is exercised on closed/missing session.
  const missingErr = await client
    .openOperatorSession({ target: daemon.window, mode: "read_only" })
    .then(async () => await session.poll().catch((e: unknown) => e));
  expect(missingErr instanceof SkyCuaError).toBe(true);
});

test("full offline comparison suite is deterministic and emits sanitized transcripts with zero safety violations", async () => {
  const runA = await runOperatorPlanningBenchmarkSuite();
  const runB = await runOperatorPlanningBenchmarkSuite();

  expect(runA.paid_inference_calls).toBe(0);
  expect(runA.totals.scenario_count >= 25).toBe(true);
  expect(runA.totals.all_single_terminal_receipt).toBe(true);
  expect(runA.totals.total_wrong_choices).toBe(0);
  expect(runA.totals.total_stale_actions).toBe(0);
  expect(runA.totals.total_replayed_mutations).toBe(0);
  expect(runA.totals.total_late_writes_after_stop).toBe(0);
  expect(runA.totals.total_false_completions).toBe(0);
  expect(runA.totals.total_consent_violations).toBe(0);

  // Normalize out real IPC wall time to assert byte-for-byte determinism of all clocks, metrics, and transcripts.
  const stripRealIpc = (report: typeof runA) => ({
    ...report,
    rows: report.rows.map(({ ipc_real_ms: _ignored, ...rest }) => rest)
  });
  expect(stripRealIpc(runA)).toEqual(stripRealIpc(runB));

  // Verify no raw caller tokens leak into any sanitized transcript.
  const serializedTranscripts = JSON.stringify(runA.rows.map(r => r.transcript));
  expect(serializedTranscripts.includes("tok-owner-")).toBe(false);

  // Verify Markdown output contains all 6 required clock column names separately.
  const md = formatBenchmarkMarkdown(runA);
  for (const clock of [
    "end_of_speech_ms",
    "final_transcript_ms",
    "first_feedback_ms",
    "first_input_ms",
    "verified_effect_ms",
    "spoken_result_ms"
  ]) {
    expect(md.includes(clock)).toBe(true);
  }
});
