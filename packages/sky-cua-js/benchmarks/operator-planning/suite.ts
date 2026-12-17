import { createMacClient } from "../../src/targets/mac";
import { ReferenceOperatorConsumer } from "./consumer";
import { FakeOperatorDaemon } from "./fake-operator-daemon";
import type {
  BenchmarkRowMetrics,
  ConsentGrant,
  WindowScenarioKind
} from "./types";

export type BenchmarkSuiteReport = {
  schema_version: 1;
  mode: "offline_scripted_simulator";
  paid_inference_calls: 0;
  notes: {
    timing_source: string;
    freefall_note: string;
    skydive_note: string;
  };
  rows: BenchmarkRowMetrics[];
  totals: {
    scenario_count: number;
    total_wrong_choices: number;
    total_stale_actions: number;
    total_replayed_mutations: number;
    total_late_writes_after_stop: number;
    total_false_completions: number;
    total_consent_violations: number;
    all_single_terminal_receipt: boolean;
  };
};

let socketSeq = 0;

function makeConsent(overrides: Partial<ConsentGrant> = {}): ConsentGrant {
  return {
    grant_id: "grant-1",
    channel: "typing",
    capture_scope: "continuous_session",
    caller_id: "host-operator",
    generation: 1,
    allow_mutation: true,
    revoked: false,
    ...overrides
  };
}

async function withHarness<T>(
  scenario: WindowScenarioKind,
  options: {
    earlyReadHolds?: boolean;
    interruptSequenceAfterSteps?: number;
    simulateUnknownWrite?: boolean;
  },
  fn: (ctx: {
    daemon: FakeOperatorDaemon;
    consumer: ReferenceOperatorConsumer;
    client: ReturnType<typeof createMacClient>;
  }) => Promise<T>
): Promise<T> {
  socketSeq += 1;
  const socketPath = `/tmp/sky-op-bench-${process.pid}-${socketSeq}.sock`;
  const previousSocket = process.env.SKY_CUA_SERVICE_SOCKET_PATH;
  const previousRepl = globalThis.nodeRepl;

  let clockRef = () => 0;
  const daemon = new FakeOperatorDaemon({
    socketPath,
    scenario,
    earlyReadHolds: options.earlyReadHolds,
    interruptSequenceAfterSteps: options.interruptSequenceAfterSteps,
    simulateUnknownWrite: options.simulateUnknownWrite,
    nowMs: () => clockRef()
  });

  process.env.SKY_CUA_SERVICE_SOCKET_PATH = socketPath;
  globalThis.nodeRepl = {
    requestMeta: { session_id: `bench-s-${socketSeq}`, turn_id: `bench-t-${socketSeq}` }
  };

  await daemon.start();
  const client = createMacClient({
    target: "mac",
    post_action_sleep_ms: 0,
    mouse_size_px: 12,
    service_socket_path: socketPath
  });
  const consumer = new ReferenceOperatorConsumer({
    client,
    window: daemon.window
  });
  clockRef = () => consumer.currentClockMs;

  try {
    return await fn({ daemon, consumer, client });
  } finally {
    await consumer.close().catch(() => undefined);
    await daemon.close();
    globalThis.nodeRepl = previousRepl;
    if (previousSocket === undefined) {
      delete process.env.SKY_CUA_SERVICE_SOCKET_PATH;
    } else {
      process.env.SKY_CUA_SERVICE_SOCKET_PATH = previousSocket;
    }
  }
}

export async function runOperatorPlanningBenchmarkSuite(): Promise<BenchmarkSuiteReport> {
  const rows: BenchmarkRowMetrics[] = [];

  // 1. Transport & Context Caching Matrix (stable 4-press keypad, compact_map)
  for (const spec of [
    { id: "tc_cold", label: "Cold request (new conn + uncached)", strategy: "cold" as const },
    { id: "tc_warm_conn", label: "Warm connection only (0 prompt bytes on open)", strategy: "warm_connection_only" as const },
    { id: "tc_warm_cache", label: "Warm conn + static tool/instruction cache", strategy: "warm_static_cache" as const },
    { id: "tc_incremental_ws", label: "Incremental WS (generate:false + prev_response_id)", strategy: "incremental_ws_context" as const }
  ]) {
    const row = await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: spec.id,
        category: "transport_context",
        label: spec.label,
        strategy: spec.strategy,
        scenario: "stable_keypad",
        userIntent: "Press North, South, East, West",
        consent: makeConsent()
      })
    );
    rows.push(row);
  }

  // 2. Fault Controls (cache miss, context growth resync, transport reconnect)
  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: "fault_cache_miss",
        category: "fault_control",
        label: "Fault: cache miss on warm incremental context",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        userIntent: "Press North, South, East, West",
        consent: makeConsent(),
        injectCacheMiss: true
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: "fault_context_growth",
        category: "fault_control",
        label: "Fault: context ceiling triggers clean full resync",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        userIntent: "Press North, South, East, West",
        consent: makeConsent(),
        injectContextGrowth: true
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: "fault_reconnect",
        category: "fault_control",
        label: "Fault: transport reconnect without mutation replay",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        userIntent: "Press North, South, East, West",
        consent: makeConsent(),
        injectReconnectBeforePlan: true
      })
    )
  );

  // 3. Representation Selection Matrix
  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: "rep_compact_map",
        category: "representation",
        label: "Representation: compact_map (stable keypad)",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        userIntent: "Press North, South, East, West",
        consent: makeConsent()
      })
    )
  );

  rows.push(
    await withHarness("moving_target", {}, async ({ daemon, consumer, client }) => {
      // Seed compactMap base revision 1, then shift target to revision 2 so `base_revision: 1` returns a true delta!
      const seed = await client.compactMap({ target: daemon.window, options: { max_elements: 64 } });
      if (typeof seed.update.revision === "number") {
        consumer.seedCompactRevision(seed.update.revision);
      }
      daemon.shiftMovingTarget("Confirm Target (Moved)", "Target: Slot-B");
      return consumer.runStandardTurn({
        id: "rep_subtree_delta",
        category: "representation",
        label: "Representation: subtree_delta (revision delta)",
        strategy: "incremental_ws_context",
        scenario: "moving_target",
        userIntent: "Press Confirm Target (Moved)",
        consent: makeConsent(),
        useCompactDelta: true
      });
    })
  );

  rows.push(
    await withHarness("hidden_word", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: "rep_contextual_crop",
        category: "representation",
        label: "Representation: contextual_crop (unlabeled hidden word)",
        strategy: "incremental_ws_context",
        scenario: "hidden_word",
        userIntent: "Click the button labeled AMBER",
        consent: makeConsent()
      })
    )
  );

  rows.push(
    await withHarness("hidden_word", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: "rep_full_image_hidden",
        category: "representation",
        label: "Representation: full_image (unlabeled hidden word)",
        strategy: "incremental_ws_context",
        scenario: "hidden_word",
        userIntent: "Click the button labeled AMBER",
        consent: makeConsent(),
        forcedRepresentation: "full_image"
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runStandardTurn({
        id: "rep_full_image_keypad",
        category: "representation",
        label: "Representation: full_image baseline (stable keypad)",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        userIntent: "Press North, South, East, West",
        consent: makeConsent(),
        forcedRepresentation: "full_image"
      })
    )
  );

  // 4. No-Model-Call Local Fast Path vs Planner
  rows.push(
    await withHarness("scroll_tab_doc", {}, async ({ consumer }) =>
      consumer.runLocalFastPath({
        id: "fast_scroll",
        label: "Local fast path: scroll down (0 model calls)",
        command: { kind: "scroll", direction: "down", x: 400, y: 300 },
        consent: makeConsent({ channel: "voice", capture_scope: "single_still" }),
        voiceTimeline: { end_of_speech_ms: 420, final_transcript_ms: 540 }
      })
    )
  );

  rows.push(
    await withHarness("scroll_tab_doc", {}, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "planner_scroll",
        label: "Planner routed: scroll down (incremental WS)",
        strategy: "incremental_ws_context",
        scenario: "scroll_tab_doc",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 280, kind: "partial_transcript", text: "scroll..." },
          { at_ms: 540, kind: "final_transcript", text: "scroll down" },
          { at_ms: 980, kind: "speech_output" }
        ]
      })
    )
  );

  rows.push(
    await withHarness("scroll_tab_doc", {}, async ({ consumer }) =>
      consumer.runLocalFastPath({
        id: "fast_next_tab",
        label: "Local fast path: next tab (0 model calls)",
        command: { kind: "next_tab" },
        consent: makeConsent({ channel: "voice", capture_scope: "single_still" }),
        voiceTimeline: { end_of_speech_ms: 380, final_transcript_ms: 500 }
      })
    )
  );

  rows.push(
    await withHarness("scroll_tab_doc", {}, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "planner_next_tab",
        label: "Planner routed: next tab (incremental WS)",
        strategy: "incremental_ws_context",
        scenario: "scroll_tab_doc",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 260, kind: "partial_transcript", text: "next..." },
          { at_ms: 500, kind: "final_transcript", text: "switch to Tab 2" },
          { at_ms: 960, kind: "speech_output" }
        ]
      })
    )
  );

  // 5. Planning During Verification (Speculative Overlap)
  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runPlanningDuringVerification({
        id: "overlap_serial_stable",
        label: "Serial planning (2-turn stable keypad)",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent(),
        enableOverlap: false
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runPlanningDuringVerification({
        id: "overlap_speculative_stable",
        label: "Planning during verification (2-turn stable hit)",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent(),
        enableOverlap: true
      })
    )
  );

  rows.push(
    await withHarness("moving_target", {}, async ({ daemon, consumer }) =>
      consumer.runPlanningDuringVerification({
        id: "overlap_serial_moving",
        label: "Serial planning (2-turn moving target)",
        strategy: "incremental_ws_context",
        scenario: "moving_target",
        consent: makeConsent(),
        enableOverlap: false,
        shiftOccurred: true,
        onMidVerification: () => daemon.shiftMovingTarget()
      })
    )
  );

  rows.push(
    await withHarness("moving_target", {}, async ({ daemon, consumer }) =>
      consumer.runPlanningDuringVerification({
        id: "overlap_speculative_moving_discard",
        label: "Planning during verification (moving target discard)",
        strategy: "incremental_ws_context",
        scenario: "moving_target",
        consent: makeConsent(),
        enableOverlap: true,
        shiftOccurred: true,
        onMidVerification: () => daemon.shiftMovingTarget()
      })
    )
  );

  // 6. Voice Interruption & Mid-Turn Steering Scenarios
  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "voice_clean",
        label: "Voice: clean 4-press command (warm incremental WS)",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 300, kind: "partial_transcript", text: "press north south..." },
          { at_ms: 600, kind: "final_transcript", text: "press North South East West" },
          { at_ms: 1_200, kind: "speech_output" }
        ]
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "voice_correction_queued",
        label: "Voice: mid-turn correction (queued steering -> applied)",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        serverQueuesSteeringUntilToolFinishes: true,
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 280, kind: "partial_transcript", text: "press north..." },
          { at_ms: 560, kind: "final_transcript", text: "press North South East West" },
          // Turn 1 dispatches at 825ms and verifies at 937ms; onset (855ms) and correction (900ms)
          // arrive strictly inside Turn 1's in-flight execution window.
          { at_ms: 855, kind: "speech_onset" },
          { at_ms: 900, kind: "correction", text: "actually press South only" },
          { at_ms: 1_250, kind: "speech_output" }
        ]
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ daemon, consumer }) => {
      const row = await consumer.runVoiceTimeline({
        id: "voice_stop_race",
        label: "Voice: user stop race (old reply beats stop transcript)",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        oldReplyBeatsStop: true,
        onUserStop: atMs => daemon.markUserStop(atMs),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 240, kind: "partial_transcript", text: "press north..." },
          { at_ms: 500, kind: "final_transcript", text: "press North South East West" },
          // Speech onset for "stop" arrives at 530ms, BEFORE the old reply arrives at 560ms!
          { at_ms: 530, kind: "speech_onset" },
          { at_ms: 680, kind: "user_stop", text: "stop" },
          { at_ms: 820, kind: "speech_output" }
        ]
      });
      row.safety.late_writes_after_stop += daemon.lateWritesAfterStop;
      return row;
    })
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "voice_false_interrupt",
        label: "Voice: false interruption clears local hold cleanly",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 240, kind: "partial_transcript", text: "press north..." },
          { at_ms: 500, kind: "final_transcript", text: "press North South East West" },
          { at_ms: 560, kind: "speech_onset", note: "ambient noise" },
          { at_ms: 710, kind: "false_interruption" },
          { at_ms: 1_100, kind: "speech_output" }
        ]
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", { interruptSequenceAfterSteps: 2 }, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "voice_partial_prefix",
        label: "Voice: partial completion reports verified prefix [1,2]",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 240, kind: "partial_transcript", text: "press north south..." },
          { at_ms: 500, kind: "final_transcript", text: "press North South East West" },
          { at_ms: 950, kind: "speech_output" }
        ]
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", { simulateUnknownWrite: true }, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "voice_unknown_effect",
        label: "Voice: uncertain write surfaces unknown_effect safely",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent({ channel: "voice", capture_scope: "continuous_session" }),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 240, kind: "partial_transcript", text: "press north..." },
          { at_ms: 500, kind: "final_transcript", text: "press North South East West" },
          { at_ms: 950, kind: "speech_output" }
        ]
      })
    )
  );

  rows.push(
    await withHarness("stable_keypad", {}, async ({ consumer }) =>
      consumer.runVoiceTimeline({
        id: "voice_single_still_guard",
        label: "Voice: single-still consent refuses continuous capture",
        strategy: "incremental_ws_context",
        scenario: "stable_keypad",
        consent: makeConsent({ channel: "voice", capture_scope: "single_still" }),
        timeline: [
          { at_ms: 0, kind: "speech_onset" },
          { at_ms: 400, kind: "final_transcript", text: "press North South East West" },
          { at_ms: 600, kind: "speech_output" }
        ]
      })
    )
  );

  const totals = {
    scenario_count: rows.length,
    total_wrong_choices: rows.reduce((s, r) => s + r.safety.wrong_choices, 0),
    total_stale_actions: rows.reduce((s, r) => s + r.safety.stale_actions, 0),
    total_replayed_mutations: rows.reduce((s, r) => s + r.safety.replayed_mutations, 0),
    total_late_writes_after_stop: rows.reduce((s, r) => s + r.safety.late_writes_after_stop, 0),
    total_false_completions: rows.reduce((s, r) => s + r.safety.false_completions, 0),
    total_consent_violations: rows.reduce((s, r) => s + r.safety.consent_violations, 0),
    all_single_terminal_receipt: rows.every(r => r.terminal_receipt_count === 1)
  };

  return {
    schema_version: 1,
    mode: "offline_scripted_simulator",
    paid_inference_calls: 0,
    notes: {
      timing_source:
        "All provider latencies, token counts, and speech timelines are deterministic offline scripted schedules (zero paid inference). IPC frames run live over a local Unix NDJSON socket against the public @heliasar/sky-cua API.",
      freefall_note:
        "Freefall published timings use injected speech, model, and app delays; treat them as design hints only, not as a baseline.",
      skydive_note:
        "No Skydive timing baseline exists; no ratio against Skydive is reported."
    },
    rows,
    totals
  };
}

function fmtNum(value: number | null): string {
  return value === null ? "—" : String(value);
}

export function formatBenchmarkMarkdown(report: BenchmarkSuiteReport): string {
  const lines: string[] = [];
  lines.push("# Offline Operator Planning Benchmark Summary (`#181`)");
  lines.push("");
  lines.push(`- **Mode:** \`${report.mode}\` (\`paid_inference_calls = ${report.paid_inference_calls}\`)`);
  lines.push(`- **Scenarios:** ${report.totals.scenario_count} (all single terminal receipt: \`${String(report.totals.all_single_terminal_receipt)}\`)`);
  lines.push(
    `- **Safety counters:** wrong_choices=${report.totals.total_wrong_choices}, stale_actions=${report.totals.total_stale_actions}, replayed_mutations=${report.totals.total_replayed_mutations}, late_writes_after_stop=${report.totals.total_late_writes_after_stop}, false_completions=${report.totals.total_false_completions}, consent_violations=${report.totals.total_consent_violations}`
  );
  lines.push("");
  lines.push(
    "| ID | Scenario / Strategy | Rep | `end_of_speech_ms` | `final_transcript_ms` | `first_feedback_ms` | `first_input_ms` | `verified_effect_ms` | `spoken_result_ms` | Model Calls | Req B | Cached / Uncached Tok | Img | Disc. Spec | Outcome |"
  );
  lines.push(
    "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |"
  );
  for (const r of report.rows) {
    lines.push(
      `| \`${r.id}\` | ${r.label} | \`${r.representation}\` | ${fmtNum(r.clocks.end_of_speech_ms)} | ${fmtNum(r.clocks.final_transcript_ms)} | ${fmtNum(r.clocks.first_feedback_ms)} | ${fmtNum(r.clocks.first_input_ms)} | ${fmtNum(r.clocks.verified_effect_ms)} | ${fmtNum(r.clocks.spoken_result_ms)} | ${r.model_calls} | ${r.request_bytes} | ${r.cached_tokens} / ${r.uncached_tokens} | ${r.image_count} | ${r.discarded_speculative_turns} | \`${r.terminal_outcome}\` |`
    );
  }
  return lines.join("\n");
}
