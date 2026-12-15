import type { SkyConfig } from "../config";
import { requestContext, setComputerUseResponseMeta, withSuspendedTimeout } from "../context";
import { invalidArgument, SkyCuaError } from "../errors";
import {
  type AppShotCaptureResult, type MacAppShot, type MacAppShotRequest,
  type MacOperation, type MacWindow, type MacWindowTarget, type WindowActionOutcome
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

type Kind = MacOperation["kind"];
type Input<K extends Kind> = { observation: MacObservation; background_only?: boolean } & Omit<Extract<MacOperation, { kind: K }>, "kind">;
type Action<K extends Kind> = (input: Input<K>, options?: MacOptions) => Promise<WindowActionOutcome>;
type Capture = (input: MacCaptureInput, options?: MacOptions) => Promise<MacCaptureResult>;

export type MacClient = { [K in Kind]: Action<K> } & {
  list_apps(options?: MacOptions): Promise<MacApp[]>;
  appshot_capture: Capture;
  get_app_state: Capture;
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
      only("element_index");
      return { kind, element_index: required("element_index") };
    case "perform_action": {
      only("element_index", "action");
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
      const observation = recordInput(value.observation, "observation");
      assertKeys(observation, ["window_id", "pid", "snapshot_id", "appshot_id"], "observation");
      const window = identity(observation);
      const snapshot_id = nonempty(observation.snapshot_id, "snapshot_id");
      const context = { ...requestContext(), appshot_id: nonempty(observation.appshot_id, "appshot_id") };
      const response = await withSuspendedTimeout(() => transport.request({
        type: "mac_action", context, window, snapshot_id, operation,
        ...(background_only && { background_only }),
        post_action_sleep_ms: config.post_action_sleep_ms
      }, {
        context, signal: signalFor(options),
        requiredCapabilities: [operation.kind === "drag_between" ? "mac.drag_between.v1" : `mac.${operation.kind}`,
          "turn.cancel", "action.post_action_sleep_ms", ...(background_only ? ["mac.background_only.v1" as const] : [])]
      }));
      try {
        if (response.type !== "mac_action") throw invalidArgument("Missing Mac action result.");
        const outcome = windowActionOutcome(response.outcome);
        setComputerUseResponseMeta();
        return outcome;
      } catch (cause) {
        throw new SkyCuaError("SKY_CUA_ACTION_OUTCOME_UNKNOWN", "Invalid Mac action reply. Observe before continuing.", {
          session_id: context.session_id, turn_id: context.turn_id, cause
        });
      }
    };
  }
  const click = action("click");
  return {
    activate_window: action("activate_window"),
    appshot_capture: capture,
    click,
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
