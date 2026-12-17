import { Buffer } from "node:buffer";
import type { SkyConfig } from "../config";
import { requestContext, setComputerUseResponseMeta, withSuspendedTimeout } from "../context";
import { invalidArgument, SkyCuaError } from "../errors";
import {
  type AppShotCaptureResult,
  type CompactContextUpdate,
  type MacAppShot,
  type MacAppShotRequest,
  type MacCompactMapOptions,
  type MacEffect,
  type MacEffectReceipt,
  type MacOperation,
  type MacSequenceStep,
  type MacWindow,
  type MacWindowTarget,
  type OperatorBasis,
  type OperatorCommand,
  type OperatorPlan,
  type OperatorSessionAction,
  type OperatorSessionMode,
  type OperatorSessionPhase,
  type OperatorSessionResult,
  type WindowActionOutcome
} from "../protocol/generated";
import { SkyCuaTransport } from "../transport/ndjson-client";
import {
  assertKeys, captureInput, captureResult, finiteNumber,
  optionalInteger, recordInput, windowActionOutcome
} from "./validation";

export type MacOptions = { signal?: AbortSignal };
export type MacApp = { pid: number; app_id?: string; windows: MacWindow[] };
export type MacObservation = Readonly<MacWindowTarget & { appshot_id: string; snapshot_id: string }>;
export type MacCaptureInput = Omit<MacAppShotRequest, "type" | "context">;
export type MacCaptureResult = AppShotCaptureResult & { appshot: MacAppShot; observation: MacObservation };

export type MacCompactMapInput = {
  target?: MacWindowTarget | MacWindow;
  frontmost?: boolean;
  options?: MacCompactMapOptions;
};

export type MacCompactMapResult = {
  window: MacWindowTarget;
  update: CompactContextUpdate;
  ax_round_trips: number;
};

export type MacOperatorSessionOpenInput = {
  target?: MacWindowTarget | MacWindow;
  frontmost?: boolean;
  mode?: OperatorSessionMode;
  ttl_ms?: number;
  wait_ms?: number;
  include_controls?: boolean;
};

export type MacOperatorPollInput = {
  after_seq?: number;
  wait_ms?: number;
  include_controls?: boolean;
};

export type MacOperatorSequenceInput = {
  kind: "sequence";
  window: MacWindowTarget;
  snapshot_id: string;
  deadline_unix_ms?: number;
  background_only?: boolean;
  reversible_presses: string[];
  steps: MacSequenceStep[];
};

export type MacOperatorPressInput = {
  kind: "press";
  window: MacWindowTarget;
  snapshot_id: string;
  step: MacSequenceStep;
};

export type MacOperatorCommandInput = {
  id: number;
  basis: OperatorBasis;
  plan: MacOperatorSequenceInput | MacOperatorPressInput;
};

export type MacOperatorProposeInput = {
  command: MacOperatorCommandInput;
  wait_ms?: number;
  include_controls?: boolean;
};

export type MacOperatorResumeInput = {
  settle_ms?: number;
  wait_ms?: number;
  include_controls?: boolean;
};

export type MacOperatorSessionHandle = {
  readonly session_id: string;
  readonly caller_token: string;
  readonly mode: OperatorSessionMode;
  readonly window: MacWindowTarget;
  readonly initial: OperatorSessionResult;
  readonly state: OperatorSessionResult;
  readonly phase: OperatorSessionPhase;
  readonly basis: OperatorBasis;
  readonly last_seq: number;
  poll(input?: MacOperatorPollInput, options?: MacOptions): Promise<OperatorSessionResult>;
  propose(input: MacOperatorProposeInput, options?: MacOptions): Promise<OperatorSessionResult>;
  revise(options?: MacOptions): Promise<OperatorSessionResult>;
  cancel(command_id: number, options?: MacOptions): Promise<OperatorSessionResult>;
  pause(options?: MacOptions): Promise<OperatorSessionResult>;
  resume(input?: MacOperatorResumeInput, options?: MacOptions): Promise<OperatorSessionResult>;
  close(options?: MacOptions): Promise<OperatorSessionResult>;
};

type Kind = MacOperation["kind"];
type Input<K extends Kind> = { observation: MacObservation; background_only?: boolean } &
  (K extends "press" | "perform_action" ? { effect?: MacEffect } : {}) & Omit<Extract<MacOperation, { kind: K }>, "kind">;
type Action<K extends Kind> = (input: Input<K>, options?: MacOptions) => Promise<WindowActionOutcome & { effect?: MacEffectReceipt }>;
type Capture = (input: MacCaptureInput, options?: MacOptions) => Promise<MacCaptureResult>;

export type MacClient = { [K in Kind]: Action<K> } & {
  list_apps(options?: MacOptions): Promise<MacApp[]>;
  appshot_capture: Capture;
  compactMap(input: MacCompactMapInput, options?: MacOptions): Promise<MacCompactMapResult>;
  get_app_state: Capture;
  openOperatorSession(
    input: MacOperatorSessionOpenInput,
    options?: MacOptions
  ): Promise<MacOperatorSessionHandle>;
  perform_secondary_action: Action<"move">;
};

function signalFor(options: MacOptions = {}): AbortSignal | undefined {
  assertKeys(recordInput(options, "options"), ["signal"], "options");
  const { signal } = options;
  if (signal !== undefined && (typeof signal?.aborted !== "boolean" ||
      typeof signal.addEventListener !== "function" || typeof signal.removeEventListener !== "function")) {
    throw invalidArgument("signal must be an AbortSignal.");
  }
  return signal;
}

function identity(value: unknown): MacWindowTarget {
  const { window_id, pid } = recordInput(value, "target");
  if (typeof window_id !== "string" || !/^[1-9][0-9]{0,9}$/.test(window_id) ||
      Number(window_id) > 0xffff_ffff || typeof pid !== "number" ||
      !Number.isInteger(pid) || pid <= 0 || pid > 0x7fff_ffff) {
    throw invalidArgument("A Mac window needs a decimal window_id and its positive pid.");
  }
  return { window_id, pid };
}

function target(value: unknown): MacWindowTarget {
  assertKeys(recordInput(value, "target"),
    ["window_id", "pid", "title", "app_id", "bounds", "focused", "hidden"], "target");
  return identity(value);
}

function nonempty(value: unknown, name: string): string {
  if (typeof value !== "string" || value.length === 0) {
    throw invalidArgument(name + " must be a non-empty string.");
  }
  return value;
}

function coordinate(value: unknown, name: string): number {
  const n = finiteNumber(value, name);
  if (n < 0) throw invalidArgument(name + " must be a pixel inside the captured image.");
  return n;
}

function checkedEffect(value: unknown): MacEffect {
  const input = recordInput(value, "effect");
  const { kind, expected } = input;
  assertKeys(input, kind === "window_title" ? ["kind", "expected"] : ["kind", "expected", "element_index"], "effect");
  const element_index = optionalInteger(input.element_index, "effect.element_index", 0, 0xffff_ffff);
  if (kind === "selected" && element_index !== undefined && typeof expected === "boolean") {
    return { kind, expected, element_index };
  }
  if (typeof expected === "string" && expected.length > 0 && Buffer.byteLength(expected) <= 256) {
    if (kind === "window_title") return { kind, expected };
    if (kind === "value" && element_index !== undefined) return { kind, expected, element_index };
  }
  throw invalidArgument("Choose an exact window_title, value or selected effect with a bounded expectation.");
}

function checkedOperation(kind: Kind, value: Record<string, unknown>): MacOperation {
  const only = (...fields: string[]) => assertKeys(value, ["observation", "background_only", ...fields], kind);
  const point = () => ({ x: coordinate(value.x, "x"), y: coordinate(value.y, "y") });
  const required = (name: string) => {
    const n = optionalInteger(value[name], name, 0, 0xffff_ffff);
    if (n === undefined) throw invalidArgument(kind + " requires " + name + ".");
    return n;
  };
  switch (kind) {
    case "press":
      only("element_index", "effect");
      return { kind, element_index: required("element_index") };
    case "perform_action": {
      only("element_index", "action", "effect");
      const { action } = value;
      if (action !== "show_menu" && action !== "pick" && action !== "increment" && action !== "decrement") {
        throw invalidArgument("Choose show_menu, pick, increment or decrement.");
      }
      return { kind, element_index: required("element_index"), action };
    }
    case "select_text":
      only("element_index", "offset", "length");
      return { kind, element_index: required("element_index"), offset: required("offset"), length: required("length") };
    case "activate_window":
      only();
      return { kind };
    case "move":
      only("x", "y");
      return { kind, ...point() };
    case "click": {
      only("x", "y", "mouse_button", "click_count");
      const button = value.mouse_button;
      if (button !== undefined && button !== "left" && button !== "right" && button !== "l" && button !== "r") {
        throw invalidArgument("Mac click supports the left and right buttons.");
      }
      return { kind, ...point(), mouse_button: button, click_count: optionalInteger(value.click_count, "click_count", 1, 3) };
    }
    case "drag_between": {
      only("from_x", "from_y", "destination", "to_x", "to_y");
      const dest = recordInput(value.destination, "destination");
      assertKeys(dest, ["window_id", "pid", "snapshot_id", "appshot_id"], "destination");
      return {
        kind, from_x: coordinate(value.from_x, "from_x"), from_y: coordinate(value.from_y, "from_y"),
        destination: { ...identity(dest), appshot_id: nonempty(dest.appshot_id, "appshot_id"), snapshot_id: nonempty(dest.snapshot_id, "snapshot_id") },
        to_x: coordinate(value.to_x, "to_x"), to_y: coordinate(value.to_y, "to_y")
      };
    }
    case "drag":
      only("from_x", "from_y", "to_x", "to_y");
      return {
        kind, from_x: coordinate(value.from_x, "from_x"), from_y: coordinate(value.from_y, "from_y"),
        to_x: coordinate(value.to_x, "to_x"), to_y: coordinate(value.to_y, "to_y")
      };
    case "scroll": {
      only("x", "y", "direction");
      const d = value.direction;
      if (d !== "up" && d !== "down" && d !== "left" && d !== "right" &&
          d !== "u" && d !== "d" && d !== "l" && d !== "r") {
        throw invalidArgument("Specify a cardinal scroll direction.");
      }
      return { kind, ...point(), direction: d };
    }
    case "press_key":
      only("key");
      return { kind, key: nonempty(value.key, "key") };
    case "type_text":
      only("text");
      return { kind, text: nonempty(value.text, "text") };
    case "set_value": {
      only("element_index", "value");
      const index = optionalInteger(value.element_index, "element_index", 0, Number.MAX_SAFE_INTEGER);
      if (index === undefined || typeof value.value !== "string") {
        throw invalidArgument("set_value requires an observed element_index and a string value.");
      }
      return { kind, element_index: index, value: value.value };
    }
  }
}

function checkedCompactMapInput(value: unknown): {
  target?: MacWindowTarget;
  frontmost: boolean;
  options: MacCompactMapOptions;
} {
  const input = recordInput(value, "compactMap");
  assertKeys(input, ["target", "frontmost", "options"], "compactMap");
  if (input.frontmost !== undefined && typeof input.frontmost !== "boolean") {
    throw invalidArgument("frontmost must be a boolean.");
  }
  const frontmost = input.frontmost ?? false;
  const resolvedTarget = input.target === undefined ? undefined : target(input.target);
  if ((resolvedTarget !== undefined) === frontmost) {
    throw invalidArgument("compactMap requires either target or frontmost: true.");
  }
  const options: MacCompactMapOptions = {};
  if (input.options !== undefined) {
    const raw = recordInput(input.options, "options");
    assertKeys(
      raw,
      ["base_revision", "max_elements", "max_response_bytes", "focus_id", "target_id", "pruning"],
      "options"
    );
    const base_revision = optionalInteger(raw.base_revision, "options.base_revision", 0, Number.MAX_SAFE_INTEGER);
    const max_elements = optionalInteger(raw.max_elements, "options.max_elements", 1, 256);
    const max_response_bytes = optionalInteger(raw.max_response_bytes, "options.max_response_bytes", 1024, 262_144);
    const focus_id = optionalInteger(raw.focus_id, "options.focus_id", 0, Number.MAX_SAFE_INTEGER);
    const target_id = optionalInteger(raw.target_id, "options.target_id", 0, Number.MAX_SAFE_INTEGER);
    if (raw.pruning !== undefined && raw.pruning !== "safe" && raw.pruning !== "preserve_hierarchy") {
      throw invalidArgument("options.pruning must be 'safe' or 'preserve_hierarchy'.");
    }
    if (base_revision !== undefined) options.base_revision = base_revision;
    if (max_elements !== undefined) options.max_elements = max_elements;
    if (max_response_bytes !== undefined) options.max_response_bytes = max_response_bytes;
    if (focus_id !== undefined) options.focus_id = focus_id;
    if (target_id !== undefined) options.target_id = target_id;
    if (raw.pruning !== undefined) options.pruning = raw.pruning;
  }
  return { ...(resolvedTarget !== undefined ? { target: resolvedTarget } : {}), frontmost, options };
}

function checkedBasis(value: unknown): OperatorBasis {
  const input = recordInput(value, "basis");
  assertKeys(input, ["observation", "intent", "control"], "basis");
  const observation = optionalInteger(input.observation, "basis.observation", 0, Number.MAX_SAFE_INTEGER);
  const intent = optionalInteger(input.intent, "basis.intent", 0, Number.MAX_SAFE_INTEGER);
  const control = optionalInteger(input.control, "basis.control", 0, Number.MAX_SAFE_INTEGER);
  if (observation === undefined || intent === undefined || control === undefined) {
    throw invalidArgument("basis requires integer observation, intent, and control numbers.");
  }
  return { observation, intent, control };
}

function checkedSequenceStep(value: unknown, label: string): MacSequenceStep {
  const input = recordInput(value, label);
  assertKeys(input, ["id", "element_index", "effect"], label);
  const id = optionalInteger(input.id, `${label}.id`, 0, 0xffff);
  const element_index = optionalInteger(input.element_index, `${label}.element_index`, 0, 0xffff_ffff);
  if (id === undefined || element_index === undefined) {
    throw invalidArgument(`${label} requires integer id and element_index.`);
  }
  return { id, element_index, effect: checkedEffect(input.effect) };
}

function checkedOperatorCommand(value: unknown): OperatorCommand {
  const input = recordInput(value, "command");
  assertKeys(input, ["id", "basis", "plan"], "command");
  const id = optionalInteger(input.id, "command.id", 1, Number.MAX_SAFE_INTEGER);
  if (id === undefined) {
    throw invalidArgument("command.id must be a positive integer.");
  }
  const basis = checkedBasis(input.basis);
  const rawPlan = recordInput(input.plan, "command.plan");
  let plan: OperatorPlan;
  if (rawPlan.kind === "press") {
    assertKeys(rawPlan, ["kind", "window", "snapshot_id", "step"], "command.plan");
    plan = {
      kind: "press",
      window: identity(rawPlan.window),
      snapshot_id: nonempty(rawPlan.snapshot_id, "command.plan.snapshot_id"),
      step: checkedSequenceStep(rawPlan.step, "command.plan.step")
    };
  } else if (rawPlan.kind === "sequence") {
    assertKeys(
      rawPlan,
      ["kind", "window", "snapshot_id", "deadline_unix_ms", "background_only", "reversible_presses", "steps"],
      "command.plan"
    );
    if (rawPlan.background_only !== undefined && typeof rawPlan.background_only !== "boolean") {
      throw invalidArgument("command.plan.background_only must be a boolean.");
    }
    const deadline_unix_ms =
      rawPlan.deadline_unix_ms === undefined
        ? Date.now() + 4_500
        : optionalInteger(rawPlan.deadline_unix_ms, "command.plan.deadline_unix_ms", 1, Number.MAX_SAFE_INTEGER);
    if (deadline_unix_ms === undefined) {
      throw invalidArgument("command.plan.deadline_unix_ms must be a positive integer.");
    }
    if (!Array.isArray(rawPlan.reversible_presses) || rawPlan.reversible_presses.some(p => typeof p !== "string" || p.trim().length === 0)) {
      throw invalidArgument("command.plan.reversible_presses must be a list of non-empty control names.");
    }
    if (!Array.isArray(rawPlan.steps) || rawPlan.steps.length < 2 || rawPlan.steps.length > 4) {
      throw invalidArgument("command.plan.steps must contain 2 to 4 steps.");
    }
    plan = {
      kind: "sequence",
      window: identity(rawPlan.window),
      snapshot_id: nonempty(rawPlan.snapshot_id, "command.plan.snapshot_id"),
      deadline_unix_ms,
      background_only: rawPlan.background_only ?? false,
      reversible_presses: [...rawPlan.reversible_presses],
      steps: rawPlan.steps.map((step, i) => checkedSequenceStep(step, `command.plan.steps[${i}]`))
    };
  } else {
    throw invalidArgument("command.plan.kind must be 'press' or 'sequence'.");
  }
  return { id, basis, plan };
}

function checkedOpenOperatorInput(value: unknown): Extract<OperatorSessionAction, { op: "open" }> {
  const input = recordInput(value, "openOperatorSession");
  assertKeys(
    input,
    ["target", "frontmost", "mode", "ttl_ms", "wait_ms", "include_controls"],
    "openOperatorSession"
  );
  if (input.frontmost !== undefined && typeof input.frontmost !== "boolean") {
    throw invalidArgument("frontmost must be a boolean.");
  }
  const frontmost = input.frontmost ?? false;
  const resolvedTarget = input.target === undefined ? undefined : target(input.target);
  if ((resolvedTarget !== undefined) === frontmost) {
    throw invalidArgument("openOperatorSession requires either target or frontmost: true.");
  }
  if (input.mode !== undefined && input.mode !== "full" && input.mode !== "read_only") {
    throw invalidArgument("mode must be 'full' or 'read_only'.");
  }
  const ttl_ms = optionalInteger(input.ttl_ms, "ttl_ms", 100, 600_000);
  const wait_ms = optionalInteger(input.wait_ms, "wait_ms", 0, 5_000);
  if (input.include_controls !== undefined && typeof input.include_controls !== "boolean") {
    throw invalidArgument("include_controls must be a boolean.");
  }
  return {
    op: "open",
    ...(resolvedTarget !== undefined ? { target: resolvedTarget } : {}),
    frontmost,
    mode: input.mode ?? "full",
    ...(ttl_ms !== undefined ? { ttl_ms } : {}),
    ...(wait_ms !== undefined ? { wait_ms } : {}),
    include_controls: input.include_controls ?? true
  };
}

export function createMacClient(config: SkyConfig): MacClient {
  const transport = new SkyCuaTransport(config);

  const capture: Capture = async (input, options) => {
    const selector = captureInput(input, target);
    const context = requestContext();
    const response = await withSuspendedTimeout(() => transport.request(
      { type: "mac_appshot", context, ...selector, frontmost: selector.frontmost ?? false },
      { context, signal: signalFor(options), requiredCapabilities: ["mac.appshot", "appshot_capture.v1", "turn.cancel"] }
    ));
    const result = captureResult(response, selector.request_id);
    const shot = result.appshot;
    const window = identity(result.application);
    if (shot?.surface !== "desktop" || shot.window_id !== window.window_id ||
        shot.action_snapshot?.session_id !== context.session_id ||
        !Array.isArray(shot.semantic_projection?.elements) ||
        (selector.target && (selector.target.pid !== window.pid || selector.target.window_id !== window.window_id))) {
      throw new SkyCuaError("SKY_CUA_INVALID_REQUEST", "The AppShot does not match the requested window or session.");
    }
    const observation = Object.freeze({
      ...window,
      appshot_id: nonempty(shot.appshot_id, "appshot_id"),
      snapshot_id: nonempty(shot.action_snapshot.snapshot_id, "snapshot_id")
    });
    setComputerUseResponseMeta();
    const action_snapshot = { ...shot.action_snapshot, session_id: context.session_id };
    return { ...result, appshot: { ...shot, action_snapshot }, observation };
  };

  function action<K extends Kind>(kind: K): Action<K> {
    return async (input, options) => {
      const value = recordInput(input, kind);
      const { background_only } = value;
      if (background_only !== undefined && typeof background_only !== "boolean") {
        throw invalidArgument("background_only must be a boolean.");
      }
      if (kind === "drag_between" && background_only) {
        throw new SkyCuaError("SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE", "Cross-window drag requires foreground pointer input.");
      }
      const operation = checkedOperation(kind, value);
      const effect = value.effect === undefined ? undefined : checkedEffect(value.effect);
      const observation = recordInput(value.observation, "observation");
      assertKeys(observation, ["window_id", "pid", "snapshot_id", "appshot_id"], "observation");
      const window = identity(observation);
      const snapshot_id = nonempty(observation.snapshot_id, "snapshot_id");
      const context = { ...requestContext(), appshot_id: nonempty(observation.appshot_id, "appshot_id") };
      const response = await withSuspendedTimeout(() => transport.request({
        type: "mac_action", context, window, snapshot_id, operation,
        ...(background_only && { background_only }),
        ...(effect && { effect }),
        post_action_sleep_ms: effect && config.implicitMacDwell ? 0 : config.post_action_sleep_ms
      }, {
        context, signal: signalFor(options),
        requiredCapabilities: [operation.kind === "drag_between" ? "mac.drag_between.v1" : `mac.${operation.kind}`,
          ...(effect ? ["mac.effect.v1" as const] : []),
          "turn.cancel", "action.post_action_sleep_ms", ...(background_only ? ["mac.background_only.v1" as const] : [])]
      }));
      try {
        if (response.type !== "mac_action") throw invalidArgument("Missing Mac action result.");
        const outcome = windowActionOutcome(response.outcome);
        const receipt = response.effect;
        if (effect && receipt) {
          assertKeys(recordInput(receipt, "effect receipt"), ["outcome", "possible_write", "revision", "reads", "fallback_reads"], "effect receipt");
        }
        if (effect && (!receipt || receipt.possible_write !== true ||
            outcome.code !== (outcome.success ? "Completed" : "SKY_CUA_ACTION_OUTCOME_UNKNOWN") ||
            receipt.outcome !== (outcome.success ? "verified" : "unknown") ||
            !Number.isSafeInteger(receipt.revision) || receipt.revision < (outcome.success ? 1 : 0) ||
            !Number.isSafeInteger(receipt.reads) || receipt.reads > 0xffff_ffff || receipt.reads < (outcome.success ? 1 : 0) ||
            !Number.isSafeInteger(receipt.fallback_reads) || receipt.fallback_reads < 0 ||
            receipt.fallback_reads > receipt.reads)) {
          throw invalidArgument("Missing or inconsistent effect receipt.");
        }
        setComputerUseResponseMeta();
        return effect ? { ...outcome, effect: receipt } : outcome;
      } catch (cause) {
        throw new SkyCuaError("SKY_CUA_ACTION_OUTCOME_UNKNOWN", "Invalid Mac action reply. Observe before continuing.", {
          session_id: context.session_id, turn_id: context.turn_id, cause
        });
      }
    };
  }
  const sendOperatorAction = async (
    action: OperatorSessionAction,
    options?: MacOptions
  ): Promise<OperatorSessionResult> => {
    const signal = signalFor(options);
    const context = requestContext();
    const response = await withSuspendedTimeout(() =>
      transport.request(
        { type: "mac_operator_session", context, action },
        {
          context,
          signal,
          requiredCapabilities: ["mac.operator_session.v1", "turn.cancel"]
        }
      )
    );
    if (response.type !== "mac_operator_session") {
      throw new SkyCuaError("SKY_CUA_INVALID_REQUEST", "Invalid Mac operator session reply.");
    }
    setComputerUseResponseMeta();
    return response.result;
  };

  const compactMap = async (
    input: MacCompactMapInput,
    options?: MacOptions
  ): Promise<MacCompactMapResult> => {
    const validated = checkedCompactMapInput(input);
    const signal = signalFor(options);
    const context = requestContext();
    const response = await withSuspendedTimeout(() =>
      transport.request(
        { type: "mac_compact_map", context, ...validated },
        {
          context,
          signal,
          requiredCapabilities: ["mac.compact_map.v1", "turn.cancel"]
        }
      )
    );
    if (response.type !== "mac_compact_map") {
      throw new SkyCuaError("SKY_CUA_INVALID_REQUEST", "Invalid Mac compact map reply.");
    }
    setComputerUseResponseMeta();
    return {
      window: response.window,
      update: response.update,
      ax_round_trips: response.ax_round_trips
    };
  };

  const openOperatorSession = async (
    input: MacOperatorSessionOpenInput,
    options?: MacOptions
  ): Promise<MacOperatorSessionHandle> => {
    const openAction = checkedOpenOperatorInput(input);
    const initial = await sendOperatorAction(openAction, options);
    const session_id = nonempty(initial.session_id, "session_id");
    const caller_token = nonempty(initial.caller_token, "caller_token");
    const sessionWindow = Object.freeze(identity(initial.window));
    let latest: OperatorSessionResult = initial;

    const callSession = async (
      action: OperatorSessionAction,
      callOptions?: MacOptions
    ): Promise<OperatorSessionResult> => {
      const next = await sendOperatorAction(action, callOptions);
      latest = next;
      return next;
    };

    return {
      session_id,
      caller_token,
      mode: initial.mode,
      window: sessionWindow,
      initial,
      get state() {
        return latest;
      },
      get phase() {
        return latest.phase;
      },
      get basis() {
        return latest.basis;
      },
      get last_seq() {
        return latest.last_seq;
      },
      async poll(pollInput: MacOperatorPollInput = {}, callOptions?: MacOptions) {
        const raw = recordInput(pollInput, "poll");
        assertKeys(raw, ["after_seq", "wait_ms", "include_controls"], "poll");
        const after_seq = optionalInteger(raw.after_seq, "after_seq", 0, Number.MAX_SAFE_INTEGER) ?? latest.last_seq;
        const wait_ms = optionalInteger(raw.wait_ms, "wait_ms", 0, 5_000) ?? 0;
        if (raw.include_controls !== undefined && typeof raw.include_controls !== "boolean") {
          throw invalidArgument("include_controls must be a boolean.");
        }
        return await callSession(
          {
            op: "poll",
            session_id,
            caller_token,
            after_seq,
            wait_ms,
            include_controls: raw.include_controls ?? true
          },
          callOptions
        );
      },
      async propose(proposeInput: MacOperatorProposeInput, callOptions?: MacOptions) {
        const raw = recordInput(proposeInput, "propose");
        assertKeys(raw, ["command", "wait_ms", "include_controls"], "propose");
        const command = checkedOperatorCommand(raw.command);
        const wait_ms = optionalInteger(raw.wait_ms, "wait_ms", 0, 5_000) ?? 4_500;
        if (raw.include_controls !== undefined && typeof raw.include_controls !== "boolean") {
          throw invalidArgument("include_controls must be a boolean.");
        }
        return await callSession(
          {
            op: "propose",
            session_id,
            caller_token,
            command,
            wait_ms,
            include_controls: raw.include_controls ?? false
          },
          callOptions
        );
      },
      async revise(callOptions?: MacOptions) {
        return await callSession({ op: "revise", session_id, caller_token }, callOptions);
      },
      async cancel(command_id: number, callOptions?: MacOptions) {
        const id = optionalInteger(command_id, "command_id", 1, Number.MAX_SAFE_INTEGER);
        if (id === undefined) {
          throw invalidArgument("cancel requires a positive integer command_id.");
        }
        return await callSession(
          { op: "cancel", session_id, caller_token, command_id: id },
          callOptions
        );
      },
      async pause(callOptions?: MacOptions) {
        return await callSession({ op: "pause", session_id, caller_token }, callOptions);
      },
      async resume(resumeInput: MacOperatorResumeInput = {}, callOptions?: MacOptions) {
        const raw = recordInput(resumeInput, "resume");
        assertKeys(raw, ["settle_ms", "wait_ms", "include_controls"], "resume");
        const settle_ms = optionalInteger(raw.settle_ms, "settle_ms", 0, 2_000);
        const wait_ms = optionalInteger(raw.wait_ms, "wait_ms", 0, 5_000);
        if (raw.include_controls !== undefined && typeof raw.include_controls !== "boolean") {
          throw invalidArgument("include_controls must be a boolean.");
        }
        return await callSession(
          {
            op: "resume",
            session_id,
            caller_token,
            ...(settle_ms !== undefined ? { settle_ms } : {}),
            ...(wait_ms !== undefined ? { wait_ms } : {}),
            include_controls: raw.include_controls ?? true
          },
          callOptions
        );
      },
      async close(callOptions?: MacOptions) {
        return await callSession({ op: "close", session_id, caller_token }, callOptions);
      }
    };
  };

  const click = action("click");
  return {
    activate_window: action("activate_window"),
    appshot_capture: capture,
    click,
    compactMap,
    drag: action("drag"),
    drag_between: action("drag_between"),
    get_app_state: capture,
    async list_apps(options) {
      const response = await withSuspendedTimeout(() => transport.request(
        { type: "list_windows" }, { requiredCapabilities: ["mac.list_windows"], signal: signalFor(options) }
      ));
      if (response.type !== "list_windows" || !Array.isArray(response.windows)) {
        throw new SkyCuaError("SKY_CUA_INVALID_REQUEST", "Invalid Mac window list.");
      }
      const apps = new Map<number, MacApp>();
      for (const window of response.windows) {
        const { pid } = identity(window);
        const app = apps.get(pid) ?? { pid, app_id: window.app_id, windows: [] };
        // Return only supported selector metadata. Daemon-specific fields
        // such as display intersections must not become capture options.
        const { window_id, title, app_id, bounds, focused, hidden } = window;
        app.windows.push({ pid, window_id, title, app_id, bounds, focused, hidden });
        apps.set(pid, app);
      }
      setComputerUseResponseMeta();
      return [...apps.values()];
    },
    move: action("move"),
    openOperatorSession,
    perform_action: action("perform_action"),
    async perform_secondary_action(input, options) {
      assertKeys(recordInput(input, "perform_secondary_action"), ["observation", "background_only", "x", "y"], "perform_secondary_action");
      const { observation, background_only, x, y } = input;
      return click({ observation, background_only, x, y, mouse_button: "right" }, options);
    },
    press: action("press"),
    press_key: action("press_key"),
    scroll: action("scroll"),
    select_text: action("select_text"),
    set_value: action("set_value"),
    type_text: action("type_text")
  };
}
