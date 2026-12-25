/**
 * Generated from crates/sky-cua-platform/tests/fixtures/service-protocol-cua-js.json.
 *
 * Keep this file data-only: the package facade owns transport and validation,
 * while this module is the versioned wire contract consumed by both lanes S
 * and J.
 */

export const PROTOCOL_VERSION = 1 as const;
export const SUPPORTED_PROTOCOL_VERSION_MIN = 1 as const;
export const SUPPORTED_PROTOCOL_VERSION_MAX = 1 as const;
export const SERVICE_VERSION = "0.1.0" as const;
export const DEFAULT_DEADLINE_MS = 30_000 as const;
export const MAX_FRAME_BYTES = 67_108_864 as const;
export const MAX_JSON_BYTES = 67_108_863 as const;
export const DEFAULT_POST_ACTION_SLEEP_MS = 100 as const;
export const DEFAULT_MOUSE_SIZE_PX = 12 as const;

export type RequestContext = {
  session_id: string;
  turn_id: string;
  deadline_ms?: number;
};

export type MouseButton = "left" | "right" | "middle" | "l" | "r" | "m";
export type ScrollDirection =
  | "up"
  | "down"
  | "left"
  | "right"
  | "u"
  | "d"
  | "l"
  | "r";

export type ActionType =
  | "click"
  | "drag"
  | "move"
  | "press_key"
  | "scroll"
  | "type_text";

export type HealthRequest = {
  type: "health";
};

export type ClickRequest = {
  type: "click";
  context: RequestContext;
  x: number;
  y: number;
  mouse_button?: MouseButton;
  click_count?: number;
  key?: string;
  post_action_sleep_ms?: number;
};

export type DragRequest = {
  type: "drag";
  context: RequestContext;
  from_x: number;
  from_y: number;
  to_x: number;
  to_y: number;
  key?: string;
  post_action_sleep_ms?: number;
};

export type GetScreenshotRequest = {
  type: "get_screenshot";
  context?: RequestContext;
  mouse_size_px?: number;
};

export type MoveRequest = {
  type: "move";
  context: RequestContext;
  x: number;
  y: number;
  key?: string;
  post_action_sleep_ms?: number;
};

export type PressKeyRequest = {
  type: "press_key";
  context: RequestContext;
  key: string;
  post_action_sleep_ms?: number;
};

export type ScrollRequest = {
  type: "scroll";
  context: RequestContext;
  direction: ScrollDirection;
  pixels?: number;
  x?: number;
  y?: number;
  key?: string;
  post_action_sleep_ms?: number;
};

export type TypeTextRequest = {
  type: "type_text";
  context: RequestContext;
  text: string;
  post_action_sleep_ms?: number;
};

export type CancelTurnRequest = {
  type: "cancel_turn";
  session_id: string;
  turn_id: string;
  reason: string;
};

export type WindowTarget = {
  window_id?: string;
  pid?: number;
  tty?: string;
  terminal_pid?: number;
  terminal_command?: string;
  terminal_cwd?: string;
  app_id?: string;
  wm_class?: string;
  title?: string;
};

export type ActivateWindowRequest = {
  type: "activate_window";
  target: WindowTarget;
  /** Optional on the v1 wire so context-free legacy callers remain readable. */
  context?: RequestContext;
};

export type AppShotCaptureFlags = {
  include_ax_text?: boolean;
};

export type AppShotCaptureRequest = {
  type: "appshot_capture";
  request_id: string;
  target?: WindowTarget;
  frontmost?: boolean;
  flags?: AppShotCaptureFlags;
};

export type MacWindowTarget = { window_id: string; pid: number };
export type MacRect = { x: number; y: number; width: number; height: number; space: string };

export type MacWindow = MacWindowTarget & {
  title?: string;
  app_id?: string;
  bounds?: MacRect;
  focused: boolean;
  hidden: boolean;
};

export type MacElement = {
  element_index: number;
  role: string;
  name: string | null;
  value: string | null;
  bounds: MacRect | null;
  semantic_actions: string[];
};

type ObservationWords = typeof SERVICE_PROTOCOL.mac.observation;

/** How far pixels and semantics were corroborated. It never authorizes input. */
export type AppShotObservation = {
  confidence: ObservationWords["confidence"][number];
  reuse: ObservationWords["reuse"][number];
  /** Why it is unverified. */
  causes?: ObservationWords["causes"][number][];
  /** One cause for each read discarded before this one. */
  rejected?: ObservationWords["causes"][number][];
};

type DesktopAppShot = {
  surface: "desktop";
  appshot_id: string;
  window_id: string;
  app_id: string;
  bounds: MacRect;
  action_snapshot: { snapshot_id: string; session_id?: string };
  semantic_projection: { elements: MacElement[]; accessibility: AppShotAccessibilityStatus };
  coverage: { semantics_complete: boolean };
  observation?: AppShotObservation;
};

export type MacAppShot = DesktopAppShot & { action_snapshot: { session_id: string } };

export type MacOperation =
  | { kind: "press"; element_index: number }
  | { kind: "perform_action"; element_index: number; action: "show_menu" | "pick" | "increment" | "decrement" }
  | { kind: "select_text"; element_index: number; offset: number; length: number }
  | { kind: "press_menu"; menu_id: string; command: number }
  | { kind: "activate_window" }
  | { kind: "click"; x: number; y: number; mouse_button?: "left" | "right" | "l" | "r"; click_count?: number }
  | { kind: "drag_between"; from_x: number; from_y: number; destination: MacWindowTarget & { appshot_id: string; snapshot_id: string }; to_x: number; to_y: number }
  | { kind: "drag"; from_x: number; from_y: number; to_x: number; to_y: number }
  | { kind: "move"; x: number; y: number }
  | { kind: "press_key"; key: string }
  | { kind: "scroll"; x: number; y: number; direction: ScrollDirection }
  | { kind: "set_value"; element_index: number; value: string }
  | { kind: "type_text"; text: string };

export type MacEffect =
  | { kind: "window_title"; expected: string }
  | { kind: "value"; element_index: number; expected: string }
  | { kind: "selected"; element_index: number; expected: boolean };

export type MacEffectReceipt = {
  outcome: "verified" | "already_at_boundary" | "refused" | "pending" | "unknown" | "no_predicate";
  possible_write: boolean;
  revision: number;
  reads: number;
  fallback_reads: number;
};

export type MacActionRequest = {
  type: "mac_action";
  context: RequestContext & { appshot_id: string };
  window: MacWindowTarget;
  snapshot_id: string;
  operation: MacOperation;
  effect?: MacEffect;
  background_only?: boolean;
  post_action_sleep_ms: number;
};

export type MacMenuCommand = {
  path: string[];
  enabled: boolean;
  mark?: string;
  shortcut?: string;
};

export type MacMenu = {
  menu_id: string;
  focused: boolean;
  complete: boolean;
  commands: MacMenuCommand[];
};

export type MacMenuRequest = {
  type: "mac_menu";
  context: RequestContext & { appshot_id: string };
  window: MacWindowTarget;
  snapshot_id: string;
};

export type MacMenuResponse = {
  type: "mac_menu";
  session_id: string;
  turn_id: string;
  snapshot_id: string;
  menu: MacMenu;
};

export type MacAppShotRequest = {
  type: "mac_appshot";
  context: RequestContext;
  request_id: string;
  target?: MacWindowTarget;
  frontmost?: boolean;
  flags?: AppShotCaptureFlags;
};

export type ControlLayer = "window" | "dialog" | "popover" | "menu";
export type CompactPruningMode = "safe" | "preserve_hierarchy";

export type MacCompactMapOptions = {
  base_revision?: number;
  max_elements?: number;
  max_response_bytes?: number;
  focus_id?: number;
  target_id?: number;
  pruning?: CompactPruningMode;
};

export type MacCompactMapRequest = {
  type: "mac_compact_map";
  context: RequestContext;
  target?: MacWindowTarget;
  frontmost?: boolean;
  options?: MacCompactMapOptions;
};

export type CompactContextUpdate = {
  kind: "reset" | "delta" | "unchanged";
  [key: string]: unknown;
};

export type MacCompactMapResponse = {
  type: "mac_compact_map";
  session_id: string;
  turn_id: string;
  window: MacWindowTarget;
  update: CompactContextUpdate;
  ax_round_trips: number;
};

export type OperatorBasis = {
  observation: number;
  intent: number;
  control: number;
};

export type MacSequenceStep = {
  id: number;
  element_index: number;
  effect: MacEffect;
};

export type MacSequence = {
  window: MacWindowTarget;
  snapshot_id: string;
  deadline_unix_ms: number;
  background_only: boolean;
  reversible_presses: string[];
  steps: MacSequenceStep[];
};

export type OperatorPress = {
  window: MacWindowTarget;
  snapshot_id: string;
  step: MacSequenceStep;
};

export type OperatorPlan =
  | ({ kind: "sequence" } & MacSequence)
  | ({ kind: "press" } & OperatorPress);

export type OperatorCommand = {
  id: number;
  basis: OperatorBasis;
  plan: OperatorPlan;
};

export type OperatorSessionMode = "full" | "read_only";

export type OperatorSessionPhase =
  | "stopped"
  | "observing"
  | "ready"
  | "working"
  | "paused"
  | "closing"
  | "closed";

export type OperatorRefusal =
  | "unsupported"
  | "not_owner"
  | "duplicate"
  | "busy"
  | "not_ready"
  | "stale"
  | "no_grant"
  | "out_of_scope"
  | "invalid";

export type OperatorCancelReason = "requested" | "interrupted" | "refused" | "deadline";
export type OperatorPauseReason = "requested" | "activity" | "observation_failed" | "unmonitored";
export type OperatorCloseReason =
  | "requested"
  | "escape"
  | "monitor_lost"
  | "disconnected"
  | "idle"
  | "malformed"
  | "foreign"
  | "uncertain_write";
export type OperatorRevisionCause = "authorized" | "intent" | "resumed" | "revoked" | "expired";

export type OperatorControl = {
  element_index: number;
  role: string;
  name: string | null;
  state_flags: string[];
  semantic_actions: string[];
};

export type OperatorControlMap = {
  window_title: string | null;
  controls: OperatorControl[];
};

export type MacSequenceEvidence = {
  id: number;
  elapsed_us: number;
  effect: MacEffectReceipt;
};

export type OperatorEventKind =
  | { type: "begin"; window: MacWindowTarget }
  | { type: "revision"; basis: OperatorBasis; cause: OperatorRevisionCause }
  | { type: "planning"; basis: OperatorBasis; snapshot_id: string }
  | {
      type: "ready";
      basis: OperatorBasis;
      appshot_id: string;
      snapshot_id: string;
      early_read_holds: boolean;
    }
  | { type: "refused"; command: number; reason: OperatorRefusal }
  | {
      type: "verified";
      command: number;
      step: MacSequenceEvidence;
      remaining: number;
      after_intent: boolean;
    }
  | { type: "superseded"; command: number; verified: number[]; skipped: number[] }
  | {
      type: "cancelled";
      command: number;
      reason: OperatorCancelReason;
      verified: number[];
      skipped: number[];
    }
  | {
      type: "unknown";
      command: number;
      verified: number[];
      possible_write: number | null;
      skipped: number[];
    }
  | { type: "paused"; reason: OperatorPauseReason }
  | { type: "closed"; reason: OperatorCloseReason };

export type OperatorEvent = {
  v: 1;
  session: string;
  seq: number;
  event: OperatorEventKind;
};

export type OperatorProposeStatus =
  | "admitted"
  | "verified"
  | "refused"
  | "superseded"
  | "cancelled"
  | "unknown";

export type OperatorProposeOutcome = {
  command_id: number;
  status: OperatorProposeStatus;
  refusal?: OperatorRefusal;
  cancel_reason?: OperatorCancelReason;
  verified: MacSequenceEvidence[];
  skipped: number[];
  possible_write?: number;
};

export type OperatorSessionAction =
  | {
      op: "open";
      target?: MacWindowTarget;
      frontmost?: boolean;
      mode?: OperatorSessionMode;
      ttl_ms?: number;
      wait_ms?: number;
      include_controls?: boolean;
    }
  | {
      op: "poll";
      session_id: string;
      caller_token: string;
      after_seq?: number;
      wait_ms?: number;
      include_controls?: boolean;
    }
  | {
      op: "propose";
      session_id: string;
      caller_token: string;
      command: OperatorCommand;
      wait_ms?: number;
      include_controls?: boolean;
    }
  | {
      op: "revise";
      session_id: string;
      caller_token: string;
    }
  | {
      op: "cancel";
      session_id: string;
      caller_token: string;
      command_id: number;
    }
  | {
      op: "pause";
      session_id: string;
      caller_token: string;
    }
  | {
      op: "resume";
      session_id: string;
      caller_token: string;
      settle_ms?: number;
      wait_ms?: number;
      include_controls?: boolean;
    }
  | {
      op: "close";
      session_id: string;
      caller_token: string;
    };

export type MacOperatorSessionRequest = {
  type: "mac_operator_session";
  context: RequestContext;
  action: OperatorSessionAction;
};

export type OperatorSessionResult = {
  session_id: string;
  caller_token?: string;
  mode: OperatorSessionMode;
  phase: OperatorSessionPhase;
  basis: OperatorBasis;
  window: MacWindowTarget;
  snapshot_id?: string;
  appshot_id?: string;
  early_read_holds?: boolean;
  controls?: OperatorControlMap;
  events: OperatorEvent[];
  last_seq: number;
  missed_events: number;
  propose?: OperatorProposeOutcome;
};

export type MacOperatorSessionResponse = {
  type: "mac_operator_session";
  session_id: string;
  turn_id: string;
  result: OperatorSessionResult;
};

/** Negotiated independently of every input capability (`mac.guidance.v1`). */
export const MAC_GUIDANCE_V1 = "mac.guidance.v1" as const;
export const MAC_GUIDANCE_MAX_MARK_ID_BYTES = 63 as const;
export const MAC_GUIDANCE_MAX_PRESENT_WAIT_MS = 2_000 as const;
export const MAC_GUIDANCE_MIN_IDLE_TTL_MS = 1_000 as const;
export const MAC_GUIDANCE_MAX_IDLE_TTL_MS = 3_600_000 as const;
export const GUIDANCE_MIN_TTL_MS = 100 as const;
export const GUIDANCE_MAX_TTL_MS = 60_000 as const;
export const GUIDANCE_MAX_PENDING_DECISION_TTL_MS = 30_000 as const;

export type GuidancePoint = { x: number; y: number };

export type GuidanceRect = { x: number; y: number; width: number; height: number };

export type GuidanceTone = "guide" | "emphasis" | "pending_decision";

export type GuidanceAuthority = "guide_only" | "pending_decision_feedback_only";

export type GuidanceMarkKindTag =
  | "point"
  | "halo"
  | "rectangle"
  | "arrow"
  | "label"
  | "ink_stroke"
  | "pending_decision";

export type GuidanceCoordinateUnit =
  | "desktop_logical_points"
  | "output_local_points"
  | "target_relative_normalized"
  | "target_relative_logical_points"
  | "pixel_region";

export type GuidancePixelTransform = {
  origin_x: number;
  origin_y: number;
  scale_x: number;
  scale_y: number;
  mapping_id?: string;
};

export type GuidanceAnchor =
  | { mode: "target_relative"; normalized?: boolean }
  | { mode: "pixel_region"; unit: GuidanceCoordinateUnit; transform: GuidancePixelTransform }
  | { mode: "desktop_logical" }
  | { mode: "output_local" };

export type GuidanceTargetRef = {
  window_id?: string;
  control_id?: string;
  target_revision?: number;
  owner_pid?: number;
};

export type GuidanceMarkGeometry =
  | { kind: "point"; position: GuidancePoint; radius_px?: number }
  | { kind: "halo"; center: GuidancePoint; radius_px: number }
  | { kind: "rectangle"; bounds: GuidanceRect; corner_radius_px?: number }
  | { kind: "arrow"; from: GuidancePoint; to: GuidancePoint }
  | { kind: "label"; position: GuidancePoint; text: string }
  | { kind: "ink_stroke"; points: GuidancePoint[]; width_px?: number }
  | { kind: "pending_decision"; bounds: GuidanceRect; decision_id: string; action_hint?: string };

/** Caller-supplied mark. Scope and authority are service-owned. */
export type GuidanceMarkInput = {
  id: string;
  target?: GuidanceTargetRef;
  screen_id?: string;
  anchor?: GuidanceAnchor;
  geometry: GuidanceMarkGeometry;
  tone?: GuidanceTone;
  ttl_ms?: number;
  reduced_motion?: boolean;
  require_capture_exclusion?: boolean;
};

export type PendingDecisionOutcome = "approved" | "refused" | "stopped" | "superseded" | "target_stale";

export type GuidanceClearReason =
  | "explicit_clear"
  | "expired"
  | "refused"
  | "stopped"
  | "superseded"
  | "target_stale"
  | "target_disappeared"
  | "target_moved_without_transform"
  | "target_ambiguous"
  | "owner_changed"
  | "inactive_space"
  | "screen_locked"
  | "permission_lost"
  | "disconnected"
  | "capture_exclusion_unsupported"
  | "capture_barrier_hidden"
  | "session_mismatch";

export type MacGuidanceOp =
  | "open"
  | "upsert"
  | "remove"
  | "pending_decision"
  | "resolve_decision"
  | "clear_session"
  | "clear_all"
  | "status"
  | "close";

export type MacGuidanceAction =
  | { op: "open"; idle_ttl_ms?: number }
  | {
      op: "upsert";
      session_id: string;
      caller_token: string;
      mark: GuidanceMarkInput;
      generation?: number;
      wait_ms?: number;
    }
  | { op: "remove"; session_id: string; caller_token: string; mark_id: string; wait_ms?: number }
  | {
      op: "pending_decision";
      session_id: string;
      caller_token: string;
      mark_id: string;
      decision_id: string;
      bounds: GuidanceRect;
      target?: GuidanceTargetRef;
      screen_id?: string;
      anchor?: GuidanceAnchor;
      action_hint?: string;
      ttl_ms?: number;
      require_capture_exclusion?: boolean;
      wait_ms?: number;
    }
  | {
      op: "resolve_decision";
      session_id: string;
      caller_token: string;
      decision_id: string;
      outcome: PendingDecisionOutcome;
      wait_ms?: number;
    }
  | { op: "clear_session"; session_id: string; caller_token: string; generation?: number; wait_ms?: number }
  | { op: "clear_all"; session_id: string; caller_token: string; wait_ms?: number }
  | { op: "status"; session_id?: string; caller_token?: string }
  | { op: "close"; session_id: string; caller_token: string; wait_ms?: number };

export type MacGuidanceRequest = {
  type: "mac_guidance";
  context: RequestContext;
  action: MacGuidanceAction;
};

export type GuidanceCapabilities = {
  supported: boolean;
  guide_only_no_input: boolean;
  capture_exclusion_proven: boolean;
  safe_capture_barrier: boolean;
  reduced_motion: boolean;
  max_marks: number;
  max_text_bytes: number;
  max_stroke_points: number;
  max_memory_bytes: number;
  max_ttl_ms: number;
  max_updates_per_sec: number;
  max_paint_cost_units: number;
  supported_mark_kinds?: GuidanceMarkKindTag[];
};

export type MacGuidanceCaptureProtection = "window_server_exclusion" | "service_capture_barrier" | "none";

export type MacGuidanceHostState = {
  available: boolean;
  visible_overlay: boolean;
  click_through: boolean;
  capture_hidden: boolean;
  screen_locked: boolean;
  permission_lost: boolean;
  reduced_motion: boolean;
  active_mark_count: number;
};

export type MacGuidanceTiming = {
  service_us: number;
  host_round_trip_us?: number;
  presented?: boolean;
  present_us?: number;
  first_paint_us?: number;
  clear_us?: number;
};

export type MacGuidanceMark = {
  id: string;
  generation: number;
  kind: GuidanceMarkKindTag;
  authority: GuidanceAuthority;
  visible: boolean;
  hidden_reason?: GuidanceClearReason;
  decision_id?: string;
  first_paint_us?: number;
  expires_at_ms: number;
};

export type MacGuidanceResult = {
  op: MacGuidanceOp;
  /** False when the overlay host refused the change; see `diagnostics`. */
  accepted: boolean;
  session_id?: string;
  /** Returned once, by `open`. */
  caller_token?: string;
  generation?: number;
  capabilities?: GuidanceCapabilities;
  capture_protection: MacGuidanceCaptureProtection;
  host: MacGuidanceHostState;
  marks: MacGuidanceMark[];
  timing: MacGuidanceTiming;
  diagnostics: WindowActionDiagnostic[];
};

export type MacGuidanceResponse = {
  type: "mac_guidance";
  session_id: string;
  turn_id: string;
  result: MacGuidanceResult;
};

export type ServiceRequest =
  | { type: "list_windows" }
  | MacAppShotRequest
  | MacCompactMapRequest
  | MacMenuRequest
  | MacOperatorSessionRequest
  | MacGuidanceRequest
  | MacActionRequest
  | HealthRequest
  | ClickRequest
  | DragRequest
  | GetScreenshotRequest
  | MoveRequest
  | PressKeyRequest
  | ScrollRequest
  | TypeTextRequest
  | ActivateWindowRequest
  | AppShotCaptureRequest
  | CancelTurnRequest;

export type CuaJsCapability =
  | typeof SERVICE_PROTOCOL.mac.capabilities[number]
  | typeof MAC_GUIDANCE_V1
  | "appshot_capture.v1"
  | "action.held_key"
  | "action.post_action_sleep_ms"
  | "linux.activate_window"
  | "linux.browser_url.v1"
  | "linux.click"
  | "linux.click.button"
  | "linux.click.count"
  | "linux.drag"
  | "linux.effect.v1"
  | "linux.get_screenshot"
  | "linux.move"
  | "linux.press_key"
  | "linux.scroll"
  | "linux.scroll.direction"
  | "linux.scroll.origin"
  | "linux.scroll.pixels"
  | "linux.sequence.v1"
  | "linux.type_text"
  | "linux.window_state.v1"
  | "screen.cursor_size"
  | "screenshot.webp"
  | "transport.max_frame_64_mib"
  | "transport.ndjson"
  | "turn.cancel";

export type HealthResponse = {
  type: "health";
  ok: boolean;
  protocol_version: 1;
  service_version: "0.1.0";
  capabilities: CuaJsCapability[];
  service_socket: string;
  desktop_env?: Record<string, string>;
  browser_env?: Record<string, string>;
};

export type ActionResponse = {
  type: ActionType;
  ok: true;
  session_id: string;
  turn_id: string;
};

export type WireScreenshot = {
  filepath: string;
  bytes_base64: string;
  /** Legacy duplicated field accepted during the protocol transition. */
  data_url?: `data:image/webp;base64,${string}`;
  mime_type: "image/webp";
  width: number;
  height: number;
};

export type GetScreenshotResponse = {
  type: "get_screenshot";
  ok: true;
  screenshots: WireScreenshot[];
};

export type CancelTurnStatus =
  | "cancel_requested"
  | "already_cancelled"
  | "not_found";

export type CancelTurnResponse = {
  type: "cancel_turn";
  ok: true;
  session_id: string;
  turn_id: string;
  status: CancelTurnStatus;
};

export type WindowActionDiagnostic = {
  code: string;
  message: string;
  details?: string;
};

export type WindowActionOutcome = {
  success: boolean;
  message: string;
  code: string;
  diagnostics: WindowActionDiagnostic[];
  agent_cursor?: unknown;
};

export type ActivateWindowResponse = {
  type: "activate_window";
  outcome: WindowActionOutcome;
};

export type AppShotAccessibilityStatus = "available" | "empty" | "unavailable";

export type CaptureBackendKind =
  | "portal_pipe_wire"
  | "portal_screenshot"
  | "x11"
  | "windows_wgc"
  | "windows_gdi"
  | "screen_capture_kit"
  | "none";

export type DisplayRef = {
  display_id: string;
  name?: string;
  index: number;
  primary: boolean;
  backend: string;
};

export type AppShotCaptureResult = {
  appshot?: DesktopAppShot;
  request_id: string;
  application: {
    name: string;
    app_id?: string;
    desktop_file_id?: string;
    pid?: number;
    window_id?: string;
    window_title?: string;
  };
  image: {
    path: string;
    mime_type: "image/png" | "image/jpeg" | "image/webp";
    size_bytes: number;
    dimensions: { width: number; height: number };
  };
  ax_status: AppShotAccessibilityStatus;
  ax_text?: string;
  capture_scope: "window";
  capture_backend: CaptureBackendKind;
  image_backend?: CaptureBackendKind;
  display?: DisplayRef;
  diagnostics: WindowActionDiagnostic[];
};

export type AppShotCaptureResponse = {
  type: "appshot_capture";
  result: AppShotCaptureResult;
};

export type CuaJsServiceErrorCode =
  | "SKY_CUA_SERVICE_RESTART_REQUIRED"
  | "SKY_CUA_SERVICE_DISCONNECTED"
  | "SKY_CUA_PROTOCOL_UNSUPPORTED"
  | "SKY_CUA_CAPABILITY_MISSING"
  | "SKY_CUA_INVALID_REQUEST"
  | "SKY_CUA_INVALID_CONTEXT"
  | "SKY_CUA_INVALID_ARGUMENT"
  | "SKY_CUA_FRAME_TOO_LARGE"
  | "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE"
  | "SKY_CUA_ACTION_OUTCOME_UNKNOWN"
  | "SKY_CUA_DEADLINE_EXCEEDED"
  | "SKY_CUA_TURN_CANCELLED"
  | "SKY_CUA_DUPLICATE_ACTIVE_TURN"
  | "SKY_CUA_CANCEL_TURN_INVALID_CONTEXT"
  | "SKY_CUA_CANCEL_TURN_INVALID_REASON"
  | "SKY_CUA_TARGET_UNAVAILABLE"
  | "SKY_CUA_INTERNAL";

export type BackendServiceErrorCode =
  | "UnsupportedEnvironment"
  | "PortalUnavailable"
  | "PortalSessionNotReady"
  | "PortalBackendMissing"
  | "PortalCapabilityMissing"
  | "PortalApprovalPending"
  | "PortalRequestDenied"
  | "CaptureBackendDowngraded"
  | "CaptureSourceGeometryMissing"
  | "CaptureFrameBlank"
  | "PipeWireUnavailable"
  | "PipeWireStreamFailed"
  | "AccessibilityUnavailable"
  | "AccessibilityCoverageLimited"
  | "SnapshotStale"
  | "ActionRequiresPhysicalInput"
  | "ActionUnsupportedForEnvironment"
  | "ServiceUnavailable"
  | "InvalidRequest"
  | "CuaActionOutcomeUnknown"
  | "NotImplemented"
  | "Internal"
  | "DesktopRequestDeadlineExceeded"
  | "PermissionRequired"
  | "WindowInOperatorSession"
  | "SKY_CUA_OPERATOR_NOT_FOUND"
  | "SKY_CUA_OPERATOR_FOREIGN"
  | "SKY_CUA_OPERATOR_BUSY"
  | "SKY_CUA_OPERATOR_NOT_READY"
  | "SKY_CUA_OPERATOR_INPUT_BUSY"
  | "SKY_CUA_GUIDANCE_NOT_OWNER"
  | "SKY_CUA_GUIDANCE_UNKNOWN_SESSION";

export type ServiceErrorCode = CuaJsServiceErrorCode | BackendServiceErrorCode;

export type ServiceErrorRetry =
  | "never"
  | "safe_after_reconnect"
  | "caller_must_restart_service";

export type ServiceError = {
  type: "error";
  /** Legacy CUA errors include this; native service errors omit it. */
  ok?: false;
  code: ServiceErrorCode;
  message: string;
  session_id?: string;
  turn_id?: string;
  retry?: ServiceErrorRetry;
};

export type ServiceResponse =
  | { type: "list_windows"; windows: MacWindow[]; diagnostics: WindowActionDiagnostic[] }
  | { type: "mac_action"; session_id: string; turn_id: string; snapshot_id: string; outcome: WindowActionOutcome; effect?: MacEffectReceipt }
  | MacCompactMapResponse
  | MacMenuResponse
  | MacOperatorSessionResponse
  | MacGuidanceResponse
  | HealthResponse
  | ActionResponse
  | GetScreenshotResponse
  | ActivateWindowResponse
  | AppShotCaptureResponse
  | CancelTurnResponse
  | ServiceError;

export type ScreenshotResult = {
  filepath: string;
  bytes: Uint8Array;
  data_url: `data:image/webp;base64,${string}`;
};

export type IdempotencyClass =
  | "idempotent_read"
  | "idempotent_set"
  | "idempotent_control"
  | "non_idempotent_mutation"
  | "not_applicable";

export const REQUEST_IDEMPOTENCY: Readonly<Record<
  ServiceRequest["type"] | "error",
  IdempotencyClass
>> = {
  health: "idempotent_read",
  list_windows: "idempotent_read",
  mac_appshot: "idempotent_read",
  mac_compact_map: "idempotent_read",
  mac_menu: "idempotent_read",
  mac_operator_session: "non_idempotent_mutation",
  mac_guidance: "non_idempotent_mutation",
  mac_action: "non_idempotent_mutation",
  click: "non_idempotent_mutation",
  drag: "non_idempotent_mutation",
  get_screenshot: "idempotent_read",
  activate_window: "idempotent_set",
  appshot_capture: "idempotent_read",
  move: "idempotent_set",
  press_key: "non_idempotent_mutation",
  scroll: "non_idempotent_mutation",
  type_text: "non_idempotent_mutation",
  cancel_turn: "idempotent_control",
  error: "not_applicable"
};

export const HEALTH_CAPABILITIES: readonly CuaJsCapability[] = [
  "action.held_key",
  "action.post_action_sleep_ms",
  "appshot_capture.v1",
  "linux.activate_window",
  "linux.browser_url.v1",
  "linux.click",
  "linux.click.button",
  "linux.click.count",
  "linux.drag",
  "linux.effect.v1",
  "linux.get_screenshot",
  "linux.move",
  "linux.press_key",
  "linux.scroll",
  "linux.scroll.direction",
  "linux.scroll.origin",
  "linux.scroll.pixels",
  "linux.sequence.v1",
  "linux.type_text",
  "linux.window_state.v1",
  "screen.cursor_size",
  "screenshot.webp",
  "transport.max_frame_64_mib",
  "transport.ndjson",
  "turn.cancel"
];

export const SERVICE_PROTOCOL = {
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "contract": "sky-cua-service-cua-js",
  "schema_version": 1,
  "wire": {
    "encoding": "ndjson",
    "newline": "\\n",
    "max_frame_bytes": 67108864,
    "max_frame_mib": 64,
    "frame_includes_newline": true,
    "max_json_bytes": 67108863,
    "request_ids": false,
    "max_in_flight_requests_per_connection": 1,
    "connections": {
      "action": "persistent",
      "control": "on_demand",
      "cancel_turn": "control"
    },
    "oversized_frame_error_code": "SKY_CUA_FRAME_TOO_LARGE",
    "malformed_request_error_code": "SKY_CUA_INVALID_REQUEST"
  },
  "protocol": {
    "version": 1,
    "supported_version_min": 1,
    "supported_version_max": 1,
    "semantic_breaks_increment_version": true,
    "additive_fields_are_ignored_by_older_readers": true
  },
  "health": {
    "request": {
      "type": "health"
    },
    "response": {
      "type": "object",
      "required": [
        "type",
        "ok",
        "protocol_version",
        "service_version",
        "capabilities",
        "service_socket"
      ],
      "properties": {
        "type": {
          "const": "health"
        },
        "ok": {
          "type": "boolean"
        },
        "protocol_version": {
          "const": 1
        },
        "service_version": {
          "type": "string",
          "const": "0.1.0"
        },
        "capabilities": {
          "type": "array",
          "items": {
            "enum": [
              "action.held_key",
              "action.post_action_sleep_ms",
              "appshot_capture.v1",
              "linux.activate_window",
              "linux.browser_url.v1",
              "linux.click",
              "linux.click.button",
              "linux.click.count",
              "linux.drag",
              "linux.effect.v1",
              "linux.get_screenshot",
              "linux.move",
              "linux.press_key",
              "linux.scroll",
              "linux.scroll.direction",
              "linux.scroll.origin",
              "linux.scroll.pixels",
              "linux.sequence.v1",
              "linux.type_text",
              "linux.window_state.v1",
              "screen.cursor_size",
              "screenshot.webp",
              "transport.max_frame_64_mib",
              "transport.ndjson",
              "turn.cancel"
            ]
          },
          "uniqueItems": true,
          "sorted": "lexicographic"
        },
        "service_socket": {
          "type": "string",
          "minLength": 1
        },
        "desktop_env": {
          "type": "object",
          "additionalProperties": {
            "type": "string"
          },
          "compatibility": "legacy_optional"
        },
        "browser_env": {
          "type": "object",
          "additionalProperties": {
            "type": "string"
          },
          "compatibility": "legacy_optional"
        }
      },
      "additionalProperties": false
    },
    "example": {
      "type": "health",
      "ok": true,
      "protocol_version": 1,
      "service_version": "0.1.0",
      "capabilities": [
        "action.held_key",
        "action.post_action_sleep_ms",
        "appshot_capture.v1",
        "linux.activate_window",
        "linux.browser_url.v1",
        "linux.click",
        "linux.click.button",
        "linux.click.count",
        "linux.drag",
        "linux.effect.v1",
        "linux.get_screenshot",
        "linux.move",
        "linux.press_key",
        "linux.scroll",
        "linux.scroll.direction",
        "linux.scroll.origin",
        "linux.scroll.pixels",
        "linux.sequence.v1",
        "linux.type_text",
        "linux.window_state.v1",
        "screen.cursor_size",
        "screenshot.webp",
        "transport.max_frame_64_mib",
        "transport.ndjson",
        "turn.cancel"
      ],
      "service_socket": "/run/user/1000/sky-cua/service.sock"
    }
  },
  "context": {
    "request_context": {
      "type": "object",
      "required": [
        "session_id",
        "turn_id"
      ],
      "properties": {
        "session_id": {
          "type": "string",
          "minLength": 1
        },
        "turn_id": {
          "type": "string",
          "minLength": 1
        },
        "deadline_ms": {
          "type": "integer",
          "minimum": 1,
          "maximum": 30000,
          "default": 30000
        }
      },
      "additionalProperties": false,
      "deadline": {
        "default_ms": 30000,
        "maximum_ms": 30000,
        "representation": "integer_milliseconds",
        "omitted_means_default": true
      }
    },
    "rules": {
      "required_for": [
        "click",
        "drag",
        "move",
        "press_key",
        "scroll",
        "type_text"
      ],
      "optional_for": [
        "get_screenshot",
        "activate_window"
      ],
      "forbidden_for": [
        "health",
        "appshot_capture"
      ],
      "cancel_turn_fields_are_context_equivalent": true,
      "session_id_and_turn_id_must_be_non_empty": true,
      "turn_key": [
        "session_id",
        "turn_id"
      ]
    }
  },
  "definitions": {
    "post_action_sleep_ms": {
      "type": "integer",
      "minimum": 0,
      "maximum": 30000,
      "default": 100,
      "zero_disables": true
    },
    "mouse_size_px": {
      "type": "integer",
      "minimum": 0,
      "maximum": 128,
      "default": 12,
      "zero_disables": true
    },
    "coordinate": {
      "type": "number",
      "finite": true
    },
    "mouse_button": {
      "type": "string",
      "enum": [
        "left",
        "right",
        "middle",
        "l",
        "r",
        "m"
      ],
      "canonical": {
        "l": "left",
        "r": "right",
        "m": "middle"
      },
      "default": "left"
    },
    "click_count": {
      "type": "integer",
      "minimum": 1,
      "maximum": 100,
      "default": 1
    },
    "held_key": {
      "type": "string",
      "minLength": 1,
      "description": "A single X keysym-style modifier or modifier chord held for the action."
    },
    "scroll_direction": {
      "type": "string",
      "enum": [
        "up",
        "down",
        "left",
        "right",
        "u",
        "d",
        "l",
        "r"
      ],
      "canonical": {
        "u": "up",
        "d": "down",
        "l": "left",
        "r": "right"
      }
    },
    "scroll_pixels": {
      "type": "integer",
      "minimum": 1,
      "maximum": 10000,
      "default": 100
    },
    "screenshot": {
      "type": "object",
      "required": [
        "filepath",
        "bytes_base64",
        "mime_type",
        "width",
        "height"
      ],
      "properties": {
        "filepath": {
          "type": "string",
          "minLength": 1
        },
        "bytes_base64": {
          "type": "string",
          "contentEncoding": "base64",
          "minLength": 1
        },
        "mime_type": {
          "const": "image/webp"
        },
        "width": {
          "type": "integer",
          "minimum": 1
        },
        "height": {
          "type": "integer",
          "minimum": 1
        }
      },
      "additionalProperties": false,
      "bytes_decode_to": "Uint8Array",
      "extension": ".webp"
    }
  },
  "requests": {
    "health": {
      "type": "object",
      "required": [
        "type"
      ],
      "properties": {
        "type": {
          "const": "health"
        }
      },
      "additionalProperties": false
    },
    "click": {
      "type": "object",
      "required": [
        "type",
        "context",
        "x",
        "y"
      ],
      "properties": {
        "type": {
          "const": "click"
        },
        "context": {
          "$ref": "#/context/request_context"
        },
        "x": {
          "$ref": "#/definitions/coordinate"
        },
        "y": {
          "$ref": "#/definitions/coordinate"
        },
        "mouse_button": {
          "$ref": "#/definitions/mouse_button"
        },
        "click_count": {
          "$ref": "#/definitions/click_count"
        },
        "key": {
          "$ref": "#/definitions/held_key"
        },
        "post_action_sleep_ms": {
          "$ref": "#/definitions/post_action_sleep_ms"
        }
      },
      "additionalProperties": false
    },
    "drag": {
      "type": "object",
      "required": [
        "type",
        "context",
        "from_x",
        "from_y",
        "to_x",
        "to_y"
      ],
      "properties": {
        "type": {
          "const": "drag"
        },
        "context": {
          "$ref": "#/context/request_context"
        },
        "from_x": {
          "$ref": "#/definitions/coordinate"
        },
        "from_y": {
          "$ref": "#/definitions/coordinate"
        },
        "to_x": {
          "$ref": "#/definitions/coordinate"
        },
        "to_y": {
          "$ref": "#/definitions/coordinate"
        },
        "key": {
          "$ref": "#/definitions/held_key"
        },
        "post_action_sleep_ms": {
          "$ref": "#/definitions/post_action_sleep_ms"
        }
      },
      "additionalProperties": false
    },
    "get_screenshot": {
      "type": "object",
      "required": [
        "type"
      ],
      "properties": {
        "type": {
          "const": "get_screenshot"
        },
        "context": {
          "$ref": "#/context/request_context",
          "required": false
        },
        "mouse_size_px": {
          "$ref": "#/definitions/mouse_size_px"
        }
      },
      "additionalProperties": false
    },
    "move": {
      "type": "object",
      "required": [
        "type",
        "context",
        "x",
        "y"
      ],
      "properties": {
        "type": {
          "const": "move"
        },
        "context": {
          "$ref": "#/context/request_context"
        },
        "x": {
          "$ref": "#/definitions/coordinate"
        },
        "y": {
          "$ref": "#/definitions/coordinate"
        },
        "key": {
          "$ref": "#/definitions/held_key"
        },
        "post_action_sleep_ms": {
          "$ref": "#/definitions/post_action_sleep_ms"
        }
      },
      "additionalProperties": false
    },
    "press_key": {
      "type": "object",
      "required": [
        "type",
        "context",
        "key"
      ],
      "properties": {
        "type": {
          "const": "press_key"
        },
        "context": {
          "$ref": "#/context/request_context"
        },
        "key": {
          "type": "string",
          "minLength": 1
        },
        "post_action_sleep_ms": {
          "$ref": "#/definitions/post_action_sleep_ms"
        }
      },
      "additionalProperties": false
    },
    "scroll": {
      "type": "object",
      "required": [
        "type",
        "context",
        "direction"
      ],
      "properties": {
        "type": {
          "const": "scroll"
        },
        "context": {
          "$ref": "#/context/request_context"
        },
        "direction": {
          "$ref": "#/definitions/scroll_direction"
        },
        "pixels": {
          "$ref": "#/definitions/scroll_pixels"
        },
        "x": {
          "$ref": "#/definitions/coordinate",
          "optional": true
        },
        "y": {
          "$ref": "#/definitions/coordinate",
          "optional": true
        },
        "key": {
          "$ref": "#/definitions/held_key"
        },
        "post_action_sleep_ms": {
          "$ref": "#/definitions/post_action_sleep_ms"
        }
      },
      "origin": {
        "both_x_and_y_required": true,
        "partial_origin_is_invalid": true
      },
      "additionalProperties": false
    },
    "type_text": {
      "type": "object",
      "required": [
        "type",
        "context",
        "text"
      ],
      "properties": {
        "type": {
          "const": "type_text"
        },
        "context": {
          "$ref": "#/context/request_context"
        },
        "text": {
          "type": "string"
        },
        "post_action_sleep_ms": {
          "$ref": "#/definitions/post_action_sleep_ms"
        }
      },
      "additionalProperties": false
    },
    "activate_window": {
      "type": "object",
      "required": [
        "type",
        "target"
      ],
      "properties": {
        "type": {
          "const": "activate_window"
        },
        "target": {
          "type": "object",
          "properties": {
            "window_id": {
              "type": "string",
              "minLength": 1
            },
            "pid": {
              "type": "integer",
              "minimum": 1,
              "maximum": 4294967295
            },
            "tty": {
              "type": "string",
              "minLength": 1
            },
            "terminal_pid": {
              "type": "integer",
              "minimum": 1,
              "maximum": 4294967295
            },
            "terminal_command": {
              "type": "string",
              "minLength": 1
            },
            "terminal_cwd": {
              "type": "string",
              "minLength": 1
            },
            "app_id": {
              "type": "string",
              "minLength": 1
            },
            "wm_class": {
              "type": "string",
              "minLength": 1
            },
            "title": {
              "type": "string",
              "minLength": 1
            }
          },
          "additionalProperties": false,
          "minProperties": 1
        },
        "context": {
          "$ref": "#/context/request_context",
          "required": false,
          "compatibility": "legacy_optional"
        }
      },
      "additionalProperties": false,
      "idempotency": "idempotent_set"
    },
    "appshot_capture": {
      "type": "object",
      "required": [
        "type",
        "request_id"
      ],
      "properties": {
        "type": {
          "const": "appshot_capture"
        },
        "request_id": {
          "type": "string",
          "minLength": 1,
          "maxLength": 128,
          "pattern": "^(?!\\.)[A-Za-z0-9._-]+$"
        },
        "target": {
          "type": "object",
          "properties": {
            "window_id": {
              "type": "string",
              "minLength": 1
            },
            "pid": {
              "type": "integer",
              "minimum": 1,
              "maximum": 4294967295
            },
            "tty": {
              "type": "string",
              "minLength": 1
            },
            "terminal_pid": {
              "type": "integer",
              "minimum": 1,
              "maximum": 4294967295
            },
            "terminal_command": {
              "type": "string",
              "minLength": 1
            },
            "terminal_cwd": {
              "type": "string",
              "minLength": 1
            },
            "app_id": {
              "type": "string",
              "minLength": 1
            },
            "wm_class": {
              "type": "string",
              "minLength": 1
            },
            "title": {
              "type": "string",
              "minLength": 1
            }
          },
          "additionalProperties": false,
          "minProperties": 1
        },
        "frontmost": {
          "type": "boolean",
          "default": false
        },
        "flags": {
          "type": "object",
          "properties": {
            "include_ax_text": {
              "type": "boolean",
              "default": true
            }
          },
          "additionalProperties": false
        }
      },
      "selector": {
        "exactly_one_of": [
          "target",
          "frontmost=true"
        ]
      },
      "additionalProperties": false,
      "idempotency": "idempotent_read"
    },
    "cancel_turn": {
      "type": "object",
      "required": [
        "type",
        "session_id",
        "turn_id",
        "reason"
      ],
      "properties": {
        "type": {
          "const": "cancel_turn"
        },
        "session_id": {
          "type": "string",
          "minLength": 1
        },
        "turn_id": {
          "type": "string",
          "minLength": 1
        },
        "reason": {
          "type": "string",
          "minLength": 1,
          "maxLength": 256
        }
      },
      "additionalProperties": false
    }
  },
  "responses": {
    "action": {
      "type": "object",
      "required": [
        "type",
        "ok",
        "session_id",
        "turn_id"
      ],
      "properties": {
        "type": {
          "enum": [
            "click",
            "drag",
            "move",
            "press_key",
            "scroll",
            "type_text"
          ]
        },
        "ok": {
          "const": true
        },
        "session_id": {
          "type": "string",
          "minLength": 1
        },
        "turn_id": {
          "type": "string",
          "minLength": 1
        }
      },
      "additionalProperties": false
    },
    "get_screenshot": {
      "type": "object",
      "required": [
        "type",
        "ok",
        "screenshots"
      ],
      "properties": {
        "type": {
          "const": "get_screenshot"
        },
        "ok": {
          "const": true
        },
        "screenshots": {
          "type": "array",
          "items": {
            "$ref": "#/definitions/screenshot"
          }
        }
      },
      "additionalProperties": false,
      "implicit_emit_image": false
    },
    "activate_window": {
      "type": "object",
      "required": [
        "type",
        "outcome"
      ],
      "properties": {
        "type": {
          "const": "activate_window"
        },
        "outcome": {
          "type": "object",
          "required": [
            "success",
            "message",
            "code",
            "diagnostics"
          ],
          "properties": {
            "success": {
              "type": "boolean"
            },
            "message": {
              "type": "string"
            },
            "code": {
              "type": "string"
            },
            "diagnostics": {
              "type": "array",
              "items": {
                "type": "object",
                "required": [
                  "code",
                  "message"
                ],
                "properties": {
                  "code": {
                    "type": "string"
                  },
                  "message": {
                    "type": "string"
                  },
                  "details": {
                    "type": "string"
                  }
                },
                "additionalProperties": false
              }
            },
            "agent_cursor": {}
          },
          "additionalProperties": false
        }
      },
      "additionalProperties": false
    },
    "appshot_capture": {
      "type": "object",
      "required": [
        "type",
        "result"
      ],
      "properties": {
        "type": {
          "const": "appshot_capture"
        },
        "result": {
          "type": "object",
          "required": [
            "request_id",
            "application",
            "image",
            "ax_status",
            "capture_scope",
            "capture_backend",
            "diagnostics"
          ],
          "properties": {
            "request_id": {
              "type": "string",
              "minLength": 1
            },
            "application": {
              "type": "object"
            },
            "image": {
              "type": "object",
              "required": [
                "path",
                "mime_type",
                "size_bytes",
                "dimensions"
              ],
              "properties": {
                "path": {
                  "type": "string",
                  "minLength": 1
                },
                "mime_type": {
                  "enum": [
                    "image/png",
                    "image/jpeg",
                    "image/webp"
                  ]
                },
                "size_bytes": {
                  "type": "integer",
                  "minimum": 1
                },
                "dimensions": {
                  "type": "object",
                  "required": [
                    "width",
                    "height"
                  ],
                  "properties": {
                    "width": {
                      "type": "integer",
                      "minimum": 1
                    },
                    "height": {
                      "type": "integer",
                      "minimum": 1
                    }
                  },
                  "additionalProperties": false
                }
              }
            },
            "ax_status": {
              "enum": [
                "available",
                "empty",
                "unavailable"
              ]
            },
            "ax_text": {
              "type": [
                "string",
                "null"
              ]
            },
            "capture_scope": {
              "const": "window"
            },
            "capture_backend": {
              "type": "string",
              "minLength": 1
            },
            "image_backend": {
              "type": [
                "string",
                "null"
              ]
            },
            "display": {
              "type": [
                "object",
                "null"
              ]
            },
            "diagnostics": {
              "type": "array"
            }
          },
          "additionalProperties": false
        }
      },
      "additionalProperties": false
    },
    "cancel_turn": {
      "type": "object",
      "required": [
        "type",
        "ok",
        "session_id",
        "turn_id",
        "status"
      ],
      "properties": {
        "type": {
          "const": "cancel_turn"
        },
        "ok": {
          "const": true
        },
        "session_id": {
          "type": "string",
          "minLength": 1
        },
        "turn_id": {
          "type": "string",
          "minLength": 1
        },
        "status": {
          "enum": [
            "cancel_requested",
            "already_cancelled",
            "not_found"
          ]
        }
      },
      "additionalProperties": false,
      "repeatable": true,
      "convergent": true
    },
    "error": {
      "type": "object",
      "required": [
        "type",
        "code",
        "message"
      ],
      "properties": {
        "type": {
          "const": "error"
        },
        "ok": {
          "const": false
        },
        "code": {
          "enum": [
            "SKY_CUA_SERVICE_RESTART_REQUIRED",
            "SKY_CUA_SERVICE_DISCONNECTED",
            "SKY_CUA_PROTOCOL_UNSUPPORTED",
            "SKY_CUA_CAPABILITY_MISSING",
            "SKY_CUA_INVALID_REQUEST",
            "SKY_CUA_INVALID_CONTEXT",
            "SKY_CUA_INVALID_ARGUMENT",
            "SKY_CUA_FRAME_TOO_LARGE",
            "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
            "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
            "SKY_CUA_DEADLINE_EXCEEDED",
            "SKY_CUA_TURN_CANCELLED",
            "SKY_CUA_DUPLICATE_ACTIVE_TURN",
            "SKY_CUA_CANCEL_TURN_INVALID_CONTEXT",
            "SKY_CUA_CANCEL_TURN_INVALID_REASON",
            "SKY_CUA_TARGET_UNAVAILABLE",
            "SKY_CUA_INTERNAL"
          ]
        },
        "message": {
          "type": "string",
          "minLength": 1
        },
        "session_id": {
          "type": "string",
          "minLength": 1,
          "optional": true
        },
        "turn_id": {
          "type": "string",
          "minLength": 1,
          "optional": true
        },
        "retry": {
          "enum": [
            "never",
            "safe_after_reconnect",
            "caller_must_restart_service"
          ],
          "optional": true
        }
      },
      "additionalProperties": false
    }
  },
  "cancel_turn": {
    "request_type": "cancel_turn",
    "response_statuses": [
      "cancel_requested",
      "already_cancelled",
      "not_found"
    ],
    "error_codes": [
      "SKY_CUA_CANCEL_TURN_INVALID_CONTEXT",
      "SKY_CUA_CANCEL_TURN_INVALID_REASON",
      "SKY_CUA_SERVICE_RESTART_REQUIRED",
      "SKY_CUA_SERVICE_DISCONNECTED"
    ],
    "control_connection_required": true,
    "does_not_share_action_connection": true,
    "wins_over_deadline": true,
    "repeatable": true,
    "convergent": true
  },
  "errors": {
    "codes": [
      "SKY_CUA_SERVICE_RESTART_REQUIRED",
      "SKY_CUA_SERVICE_DISCONNECTED",
      "SKY_CUA_PROTOCOL_UNSUPPORTED",
      "SKY_CUA_CAPABILITY_MISSING",
      "SKY_CUA_INVALID_REQUEST",
      "SKY_CUA_INVALID_CONTEXT",
      "SKY_CUA_INVALID_ARGUMENT",
      "SKY_CUA_FRAME_TOO_LARGE",
      "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
      "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
      "SKY_CUA_DEADLINE_EXCEEDED",
      "SKY_CUA_TURN_CANCELLED",
      "SKY_CUA_DUPLICATE_ACTIVE_TURN",
      "SKY_CUA_CANCEL_TURN_INVALID_CONTEXT",
      "SKY_CUA_CANCEL_TURN_INVALID_REASON",
      "SKY_CUA_TARGET_UNAVAILABLE",
      "SKY_CUA_INTERNAL"
    ],
    "semantics": {
      "SKY_CUA_SERVICE_RESTART_REQUIRED": {
        "meaning": "The service socket is absent or health could not be established; the host-owned service lifecycle must restart it.",
        "retry": "caller_must_restart_service"
      },
      "SKY_CUA_SERVICE_DISCONNECTED": {
        "meaning": "An established service connection closed before a response was complete.",
        "retry": "safe_after_reconnect"
      },
      "SKY_CUA_PROTOCOL_UNSUPPORTED": {
        "meaning": "Health reported a protocol version outside the inclusive generated range.",
        "retry": "never"
      },
      "SKY_CUA_CAPABILITY_MISSING": {
        "meaning": "Health did not advertise the method or edge capability required by the request.",
        "retry": "never"
      },
      "SKY_CUA_INVALID_REQUEST": {
        "meaning": "The NDJSON line is malformed JSON or violates the discriminated request shape.",
        "retry": "never"
      },
      "SKY_CUA_INVALID_CONTEXT": {
        "meaning": "A mutation did not provide non-empty session_id and turn_id.",
        "retry": "never"
      },
      "SKY_CUA_INVALID_ARGUMENT": {
        "meaning": "An action field, alias, range, or paired origin is invalid.",
        "retry": "never"
      },
      "SKY_CUA_FRAME_TOO_LARGE": {
        "meaning": "The JSON payload plus its newline exceeds the 64 MiB frame limit.",
        "retry": "never"
      },
      "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE": {
        "meaning": "No verified background-only route exists for this action. Nothing was sent.",
        "retry": "never"
      },
      "SKY_CUA_ACTION_OUTCOME_UNKNOWN": {
        "meaning": "A non-idempotent mutation may have reached the daemon but its response was lost.",
        "retry": "never"
      },
      "SKY_CUA_DEADLINE_EXCEEDED": {
        "meaning": "The 30 second action deadline elapsed after the cancellation request completed.",
        "retry": "never"
      },
      "SKY_CUA_TURN_CANCELLED": {
        "meaning": "Cancellation won before the action completed and the daemon stopped the turn.",
        "retry": "never"
      },
      "SKY_CUA_DUPLICATE_ACTIVE_TURN": {
        "meaning": "Another request is still active for this session and turn.",
        "retry": "never"
      },
      "SKY_CUA_CANCEL_TURN_INVALID_CONTEXT": {
        "meaning": "CancelTurn did not provide non-empty session_id and turn_id.",
        "retry": "never"
      },
      "SKY_CUA_CANCEL_TURN_INVALID_REASON": {
        "meaning": "CancelTurn reason was empty or longer than 256 characters.",
        "retry": "never"
      },
      "SKY_CUA_TARGET_UNAVAILABLE": {
        "meaning": "The requested compatibility target is intentionally unavailable on this platform.",
        "retry": "never"
      },
      "SKY_CUA_INTERNAL": {
        "meaning": "The service failed without a more specific stable contract error.",
        "retry": "never"
      }
    },
    "disconnect_mapping": {
      "before_write": "SKY_CUA_SERVICE_DISCONNECTED",
      "after_write_idempotent": "retry_once_after_reconnect",
      "after_write_mutation": "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
      "missing_socket_or_health_failure": "SKY_CUA_SERVICE_RESTART_REQUIRED"
    },
    "deadline_mapping": {
      "deadline_ms": 30000,
      "cancel_request": "cancel_turn",
      "cancel_wins": true,
      "cancelled": "SKY_CUA_TURN_CANCELLED",
      "expired": "SKY_CUA_DEADLINE_EXCEEDED"
    }
  },
  "idempotency": {
    "exhaustive": true,
    "classification": {
      "health": "idempotent_read",
      "list_windows": "idempotent_read",
      "mac_appshot": "idempotent_read",
      "mac_compact_map": "idempotent_read",
      "mac_menu": "idempotent_read",
      "mac_operator_session": "non_idempotent_mutation",
      "mac_guidance": "non_idempotent_mutation",
      "mac_action": "non_idempotent_mutation",
      "click": "non_idempotent_mutation",
      "drag": "non_idempotent_mutation",
      "get_screenshot": "idempotent_read",
      "activate_window": "idempotent_set",
      "appshot_capture": "idempotent_read",
      "move": "idempotent_set",
      "press_key": "non_idempotent_mutation",
      "scroll": "non_idempotent_mutation",
      "type_text": "non_idempotent_mutation",
      "cancel_turn": "idempotent_control",
      "error": "not_applicable"
    },
    "retry_policy": {
      "known_pre_write_failure": "reconnect_and_retry_once_if_idempotent",
      "completed_idempotent_request": "retry_once_only_after_daemon_classification",
      "ambiguous_mutation": "never_retry_return_action_outcome_unknown",
      "deadline": "send_cancel_turn_then_return_deadline_or_cancel_error",
      "service_unavailable": "return_service_restart_required"
    }
  },
  "screenshot": {
    "wire_mime_type": "image/webp",
    "wire_extension": ".webp",
    "bytes_field": "bytes_base64",
    "canonical_base64_only": true,
    "decoded_bytes_type": "Uint8Array",
    "data_url_prefix": "data:image/webp;base64,",
    "implicit_emit_image": false,
    "array_result": true,
    "cursor_size_default_px": 12,
    "cursor_size_zero_disables": true
  },
  "compatibility": {
    "linux_methods": [
      "activate_window",
      "appshot_capture",
      "click",
      "drag",
      "get_screenshot",
      "move",
      "press_key",
      "scroll",
      "type_text"
    ],
    "root_export": "sky",
    "import_is_lazy": true,
    "service_lifecycle_owner": "sky_cua_client_mcp",
    "js_facade_may_start_or_restart_service": false,
    "mac_methods": [
      "activate_window",
      "appshot_capture",
      "click",
      "compactMap",
      "drag",
      "drag_between",
      "get_app_state",
      "list_apps",
      "move",
      "openGuidance",
      "openOperatorSession",
      "perform_action",
      "perform_secondary_action",
      "press",
      "press_key",
      "scroll",
      "select_text",
      "set_value",
      "type_text"
    ]
  },
  "mac": {
    "capabilities": [
      "action.post_action_sleep_ms",
      "appshot_capture.v1",
      "mac.list_windows",
      "mac.appshot",
      "mac.background_only.v1",
      "mac.compact_map.v1",
      "mac.activate_window",
      "mac.click",
      "mac.drag",
      "mac.drag_between.v1",
      "mac.effect.v1",
      "mac.menu.v1",
      "mac.move",
      "mac.operator_session.v1",
      "mac.perform_action",
      "mac.press",
      "mac.press_key",
      "mac.scroll",
      "mac.select_text",
      "mac.sequence.v1",
      "mac.set_value",
      "mac.type_text",
      "transport.max_frame_64_mib",
      "transport.ndjson",
      "turn.cancel"
    ],
    "observation": {
      "confidence": ["verified", "unverified"],
      "reuse": ["revalidate", "read_only"],
      "causes": [
        "service_changed",
        "authority_changed",
        "owner_changed",
        "window_changed",
        "attachments_changed",
        "attachments_unconfirmed",
        "displays_changed",
        "focus_changed",
        "frame_fence_unavailable",
        "frame_changed",
        "frame_unconfirmed",
        "effect_unconfirmed",
        "semantics_unavailable",
        "semantics_partial",
        "semantics_changed",
        "semantics_unconfirmed"
      ]
    },
    "requests": {
      "list": {
        "type": "list_windows"
      },
      "capture": {
        "type": "mac_appshot",
        "context": {
          "session_id": "s",
          "turn_id": "t"
        },
        "request_id": "shot",
        "target": {
          "window_id": "34",
          "pid": 77
        },
        "frontmost": false,
        "flags": {
          "include_ax_text": true
        }
      },
      "activate_window": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "activate_window"
        },
        "post_action_sleep_ms": 0
      },
      "click": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "click",
          "x": 12.0,
          "y": 12.5,
          "mouse_button": "right",
          "click_count": 1
        },
        "post_action_sleep_ms": 0
      },
      "drag": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "drag",
          "from_x": 1.0,
          "from_y": 2.0,
          "to_x": 4.0,
          "to_y": 6.0
        },
        "post_action_sleep_ms": 0
      },
      "drag_between": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "drag_between",
          "from_x": 1.0,
          "from_y": 2.0,
          "destination": {
            "pid": 88,
            "window_id": "35",
            "appshot_id": "dest",
            "snapshot_id": "next"
          },
          "to_x": 4.0,
          "to_y": 6.0
        },
        "post_action_sleep_ms": 0
      },
      "move": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "move",
          "x": 2.5,
          "y": 3.0
        },
        "post_action_sleep_ms": 0
      },
      "press_key": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "press_key",
          "key": "Cmd+A"
        },
        "post_action_sleep_ms": 0
      },
      "scroll": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "scroll",
          "x": 4.0,
          "y": 5.0,
          "direction": "down"
        },
        "post_action_sleep_ms": 0
      },
      "set_value": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "set_value",
          "element_index": 1,
          "value": "test"
        },
        "post_action_sleep_ms": 0
      },
      "type_text": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "type_text",
          "text": "example"
        },
        "post_action_sleep_ms": 0
      },
      "press": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "press",
          "element_index": 1
        },
        "post_action_sleep_ms": 0
      },
      "perform_action": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "perform_action",
          "element_index": 1,
          "action": "show_menu"
        },
        "post_action_sleep_ms": 0
      },
      "select_text": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "select_text",
          "element_index": 1,
          "offset": 2,
          "length": 3
        },
        "post_action_sleep_ms": 0
      },
      "menu": {
        "type": "mac_menu",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state"
      },
      "press_menu": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "press_menu",
          "menu_id": "menu",
          "command": 3
        },
        "post_action_sleep_ms": 0
      },
      "checked_press": {
        "type": "mac_action",
        "context": {
          "session_id": "s",
          "turn_id": "t",
          "appshot_id": "opaque"
        },
        "window": {
          "window_id": "34",
          "pid": 77
        },
        "snapshot_id": "state",
        "operation": {
          "kind": "press",
          "element_index": 1
        },
        "post_action_sleep_ms": 0,
        "effect": {
          "kind": "window_title",
          "expected": "Document 2"
        }
      }
    },
    "receipt": {
      "outcome": "verified",
      "possible_write": true,
      "revision": 1,
      "reads": 1,
      "fallback_reads": 0
    }
  }
} as const;

export type ProtocolFixture = typeof SERVICE_PROTOCOL;

export const SERVICE_ERROR_CODES = SERVICE_PROTOCOL.errors.codes as readonly ServiceErrorCode[];
export const CANCEL_TURN_ERROR_CODES = SERVICE_PROTOCOL.cancel_turn.error_codes as
  readonly ServiceErrorCode[];
export const CANCEL_TURN_STATUSES = SERVICE_PROTOCOL.cancel_turn.response_statuses as
  readonly CancelTurnStatus[];
