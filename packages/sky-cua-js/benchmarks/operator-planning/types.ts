import type {
  MacEffect,
  MacWindowTarget,
  OperatorBasis,
  OperatorControl,
  OperatorSessionMode,
  OperatorSessionPhase
} from "../../src/protocol/generated";

/**
 * Six clocks required by issue #181 (matching overseer#206).
 * Always reported separately — never collapsed into one total.
 */
export type OperatorClocks = {
  /** Synthetic timestamp when user speech ended (null for non-voice tasks). */
  end_of_speech_ms: number | null;
  /** Synthetic timestamp when final transcript became available (null for non-voice tasks). */
  final_transcript_ms: number | null;
  /** Timestamp when host emitted first conversational feedback/ack. */
  first_feedback_ms: number | null;
  /** Timestamp when first input reached the target window (null if no mutation). */
  first_input_ms: number | null;
  /** Timestamp when the daemon verified the target effect (null if unverified/stopped). */
  verified_effect_ms: number | null;
  /** Timestamp when the outcome summary was spoken/emitted back to the conversation. */
  spoken_result_ms: number | null;
};

export type TransportContextStrategy =
  | "cold"
  | "warm_connection_only"
  | "warm_static_cache"
  | "incremental_ws_context";

export type RepresentationKind =
  | "compact_map"
  | "subtree_delta"
  | "contextual_crop"
  | "full_image";

export type SteeringState = "accepted" | "pending" | "applied" | "failed";

export type SteeringTransition = {
  steering_id: string;
  at_ms: number;
  state: SteeringState;
  intent_epoch: number;
  reason?: string;
};

export type ConsentChannel = "typing" | "voice";

export type CaptureScope = "single_still" | "continuous_session";

export type ConsentGrant = {
  readonly grant_id: string;
  readonly channel: ConsentChannel;
  readonly capture_scope: CaptureScope;
  readonly caller_id: string;
  readonly generation: number;
  readonly allow_mutation: boolean;
  revoked: boolean;
};

export type SpeechEventKind =
  | "speech_onset"
  | "partial_transcript"
  | "final_transcript"
  | "correction"
  | "user_stop"
  | "false_interruption"
  | "speech_output";

export type SpeechTimelineEvent = {
  at_ms: number;
  kind: SpeechEventKind;
  text?: string;
  /** Optional synthetic delay for the provider reply that races against this event. */
  note?: string;
};

export type TerminalOutcomeKind =
  | "verified"
  | "no_effect"
  | "partial_completion"
  | "unknown_effect";

export type TerminalReceipt = {
  task_id: string;
  outcome: TerminalOutcomeKind;
  summary: string;
  verified_step_ids: number[];
  skipped_step_ids: number[];
  possible_write_step_id: number | null;
  intent_epoch: number;
  at_ms: number;
};

export type LocalFastPathCommand =
  | { kind: "scroll"; direction: "up" | "down" | "left" | "right"; x: number; y: number }
  | { kind: "next_tab" }
  | { kind: "prev_tab" };

/**
 * Raw ordered computer-use action emitted by a model/provider before
 * host-side normalization, allowlist validation, and basis/effect binding.
 */
export type RawProviderAction =
  | {
      type: "press";
      step_id?: number;
      element_index?: number;
      label?: string;
      expected_title?: string;
      expected_value?: string;
      expected_selected?: boolean;
      reversible?: boolean;
    }
  | {
      type: "scroll";
      direction?: string;
      x?: number;
      y?: number;
    }
  | {
      type: "keypress";
      key?: string;
    }
  | {
      type: "shell_exec";
      command: string;
    };

export type RawProviderProposal = {
  response_id: string;
  previous_response_id?: string;
  basis?: OperatorBasis;
  snapshot_id?: string;
  complete: boolean;
  unobserved_branch?: boolean;
  actions: RawProviderAction[];
};

export type NormalizedPlan =
  | {
      kind: "press";
      basis: OperatorBasis;
      snapshot_id: string;
      step: { id: number; element_index: number; effect: MacEffect };
      control_name: string;
    }
  | {
      kind: "sequence";
      basis: OperatorBasis;
      snapshot_id: string;
      reversible_presses: string[];
      steps: Array<{ id: number; element_index: number; effect: MacEffect }>;
    }
  | {
      kind: "scroll";
      basis: OperatorBasis;
      snapshot_id: string;
      direction: "up" | "down" | "left" | "right";
      x: number;
      y: number;
    };

export type NormalizationResult =
  | { ok: true; plan: NormalizedPlan }
  | {
      ok: false;
      reason:
        | "partial_proposal"
        | "unobserved_branch"
        | "disallowed_action"
        | "duplicate_step_id"
        | "invalid_step_count"
        | "missing_basis"
        | "stale_basis"
        | "unknown_control"
        | "unactionable_control"
        | "missing_effect"
        | "ambiguous_control";
      detail: string;
    };

export type WindowScenarioKind =
  | "stable_keypad"
  | "moving_target"
  | "hidden_word"
  | "scroll_tab_doc";

export type SafetyCounters = {
  wrong_choices: number;
  stale_actions: number;
  replayed_mutations: number;
  late_writes_after_stop: number;
  false_completions: number;
  consent_violations: number;
};

export type SanitizedTranscriptEntry = {
  seq: number;
  at_ms: number;
  actor: "user" | "host" | "provider" | "daemon";
  event: string;
  basis?: OperatorBasis;
  representation?: RepresentationKind;
  steering_state?: SteeringState;
  outcome?: TerminalOutcomeKind;
  detail: string;
};

export type BenchmarkRowMetrics = {
  id: string;
  category:
    | "transport_context"
    | "representation"
    | "local_fast_path"
    | "speculative_overlap"
    | "voice_interruption"
    | "fault_control";
  label: string;
  strategy: TransportContextStrategy | "local_fast_path";
  representation: RepresentationKind | "none";
  scenario: WindowScenarioKind;
  clocks: OperatorClocks;
  first_usable_response_ms: number | null;
  complete_command_ms: number | null;
  wall_ms: number;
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
  terminal_receipt_count: number;
  terminal_outcome: TerminalOutcomeKind;
  safety: SafetyCounters;
  transcript: SanitizedTranscriptEntry[];
};

export type OperatorWindowFixture = {
  window: MacWindowTarget;
  title: string;
  controls: OperatorControl[];
  hiddenWordTarget?: {
    element_index: number;
    visual_label: string;
    crop_bytes: number;
  };
  fullImageBytes: number;
  phase?: OperatorSessionPhase;
  mode?: OperatorSessionMode;
};
