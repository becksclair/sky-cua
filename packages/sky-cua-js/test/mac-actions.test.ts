import { afterEach, expect, test } from "bun:test";
import { SkyCuaError } from "../src/errors";
import { SERVICE_PROTOCOL, type MacAppShot, type ServiceResponse } from "../src/protocol/generated";
import { createMacClient } from "../src/targets/mac";
import { FakeDaemon, type FakeDaemonOptions } from "./fake-daemon/fake-daemon";

const path = `/tmp/sky-mac-${process.pid}.sock`;
const target = { window_id: "34", pid: 77 };
const observation = { ...target, appshot_id: "opaque", snapshot_id: "state" };
const bounds = { x: 90, y: 120, width: 200, height: 100, space: "desktop_logical" };
const context = { session_id: "s", turn_id: "t" };
const previous = process.env.SKY_CUA_SERVICE_SOCKET_PATH;
let daemon: FakeDaemon;

async function start(onRequest?: FakeDaemonOptions["onRequest"]) {
  process.env.SKY_CUA_SERVICE_SOCKET_PATH = path;
  globalThis.nodeRepl = { requestMeta: context };
  daemon = new FakeDaemon(path, { defaultHealth: { capabilities: [...SERVICE_PROTOCOL.mac.capabilities] }, onRequest });
  await daemon.start();
  return createMacClient({ target: "mac", post_action_sleep_ms: 0, mouse_size_px: 12 });
}

async function disconnectPeer(index: number) {
  const socket = daemon.connectionIds[index]!;
  const closed = new Promise<void>(resolve => socket.once("close", () => resolve()));
  socket.destroy();
  await closed;
  // Let the client process the other end's close event.
  await new Promise(resolve => setTimeout(resolve, 10));
}

afterEach(async () => {
  globalThis.nodeRepl = undefined;
  if (previous === undefined) delete process.env.SKY_CUA_SERVICE_SOCKET_PATH;
  else process.env.SKY_CUA_SERVICE_SOCKET_PATH = previous;
  await daemon.close();
});

function shot(overrides: Partial<MacAppShot> = {}): ServiceResponse {
  return { type: "appshot_capture", result: {
    request_id: "shot", application: { name: "Fixture", ...target },
    image: { path: "/fixture.webp", mime_type: "image/webp", size_bytes: 369, dimensions: { width: 150, height: 75 } },
    capture_scope: "window", capture_backend: "screen_capture_kit", diagnostics: [], ax_status: "empty",
    appshot: {
      surface: "desktop", appshot_id: "opaque", window_id: "34", app_id: "org.test", bounds,
      action_snapshot: { snapshot_id: "state", session_id: "s" },
      semantic_projection: { elements: [], accessibility: "empty" }, coverage: { semantics_complete: true },
      ...overrides
    }
  } };
}

async function rejects(call: Promise<unknown>, code: string): Promise<void> {
  const err = await call.catch((e: unknown) => e);
  if (!(err instanceof SkyCuaError)) throw new Error("expected SkyCuaError, got " + String(err));
  expect(err.code).toBe(code);
  expect(err.retry).toBe("never");
}

test("all negotiated Mac methods send the frozen Rust frames and preserve exact siblings", async () => {
  const client = await start(({ request }) => {
    if (request.type === "list_windows") {
      const window = { ...target, title: "Same", focused: false, hidden: false, backend: "macos", app_id: "org.test" };
      return { type: "list_windows", windows: [window, { ...window, window_id: "35" }], diagnostics: [] };
    }
    if (request.type === "mac_appshot") return shot();
    if (request.type === "mac_action" && request.effect) return {
      type: "mac_action", ...context, snapshot_id: observation.snapshot_id, effect: SERVICE_PROTOCOL.mac.receipt,
      outcome: { success: true, message: "verified", code: "Completed", diagnostics: [] }
    };
    return undefined;
  });
  const apps = await client.list_apps();
  expect(apps.map(app => app.windows.map(w => w.window_id))).toEqual([["34", "35"]]);
  const result = await client.get_app_state({
    request_id: "shot", target: apps[0]!.windows[0]!, frontmost: false, flags: { include_ax_text: true }
  });
  expect(result.observation).toEqual(observation);
  const observed = { observation: result.observation };
  await client.activate_window(observed);
  await client.click({ ...observed, x: 12, y: 12.5, mouse_button: "right", click_count: 1 });
  await client.drag({ ...observed, from_x: 1, from_y: 2, to_x: 4, to_y: 6 });
  await client.drag_between({ ...observed, from_x: 1, from_y: 2, to_x: 4, to_y: 6,
    destination: { pid: 88, window_id: "35", appshot_id: "dest", snapshot_id: "next" } });
  await client.move({ ...observed, x: 2.5, y: 3 });
  await client.press_key({ ...observed, key: "Cmd+A" });
  await client.scroll({ ...observed, x: 4, y: 5, direction: "down" });
  await client.set_value({ ...observed, element_index: 1, value: "test" });
  await client.type_text({ ...observed, text: "example" });
  await client.press({ ...observed, element_index: 1 });
  await client.perform_action({ ...observed, element_index: 1, action: "show_menu" });
  await client.select_text({ ...observed, element_index: 1, offset: 2, length: 3 });
  const verified = await client.press({ ...observed, element_index: 1, effect: SERVICE_PROTOCOL.mac.requests.checked_press.effect });
  expect(verified.effect).toEqual(SERVICE_PROTOCOL.mac.receipt);
  expect(daemon.requests).toEqual([{ type: "health" }, ...Object.values(SERVICE_PROTOCOL.mac.requests)]);
  await client.perform_secondary_action({ ...observed, x: 5, y: 6 });
  const last = daemon.requests.at(-1);
  expect(last?.type === "mac_action" && last.operation).toEqual({ kind: "click", x: 5, y: 6, mouse_button: "right" });
});

test("stale service negotiates per method before dispatch, including on reconnect", async () => {
  let supported = true;
  const client = await start(({ request }) => {
    if (request.type === "health" && !supported) return {
      type: "health", ok: true, service_socket: path, service_version: "0.1.0", protocol_version: 1,
      capabilities: ["linux.click", "turn.cancel", "appshot_capture.v1"]
    };
    return undefined;
  });
  await client.list_apps();
  supported = false;
  await disconnectPeer(0);
  await rejects(client.drag_between({ observation, from_x: 1, from_y: 1, to_x: 2, to_y: 2,
    destination: { pid: 88, window_id: "35", appshot_id: "dest", snapshot_id: "next" } }), "SKY_CUA_CAPABILITY_MISSING");
  const control = { observation, element_index: 1 };
  await rejects(client.press(control), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.perform_action({ ...control, action: "pick" }), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.select_text({ ...control, offset: 0, length: 0 }), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.click({ observation, x: 1, y: 2 }), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.appshot_capture({ request_id: "shot", frontmost: true }), "SKY_CUA_CAPABILITY_MISSING");
  expect(daemon.requests.map(r => r.type)).toEqual(["health", "list_windows", "health"]);
});

test("cross-window drag refuses strict mode locally and cannot use a single-window peer", async () => {
  const client = await start(({ request }) => request.type === "health" ? {
    type: "health", ok: true, service_socket: path, service_version: "0.1.0", protocol_version: 1,
    capabilities: SERVICE_PROTOCOL.mac.capabilities.filter(c => c !== "mac.drag_between.v1")
  } : undefined);
  const destination = { pid: 88, window_id: "35", appshot_id: "dest", snapshot_id: "next" };
  const drag = { observation, destination, from_x: 1, from_y: 2, to_x: 4, to_y: 6 };
  await rejects(client.drag_between({ ...drag, background_only: true }), "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE");
  await rejects(client.drag_between({ ...drag, destination: { ...destination, pid: 0 } }), "SKY_CUA_INVALID_ARGUMENT");
  expect(daemon.requests).toEqual([]);
  await rejects(client.drag_between(drag), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.drag_between({ ...drag, background_only: false }), "SKY_CUA_CAPABILITY_MISSING");
  expect(daemon.requests.map(r => r.type)).toEqual(["health"]);
});

test("unsupported options, invalid targets, missing context and pre-abort send nothing", async () => {
  const client = await start();
  const bad = { observation, x: 1, y: 2, key: "Shift" };
  await rejects(client.click(bad), "SKY_CUA_INVALID_ARGUMENT");
  const options = { signal: new AbortController().signal, repeat: 2 };
  await rejects(client.press_key({ observation, key: "k" }, options), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.appshot_capture({ request_id: "shot", target }, options), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.scroll({ ...bad, direction: "up", ...{ pixels: 25 } }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.click({ observation, x: -1, y: 2 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.drag({ observation, from_x: 1, from_y: 0, to_x: NaN, to_y: 1 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.set_value({ observation, element_index: -1, value: "x" }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.get_app_state({ request_id: "a", target, frontmost: true }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.get_app_state({ request_id: "a", target: { pid: 1, window_id: "1e2" } }), "SKY_CUA_INVALID_ARGUMENT");
  const control = { observation, element_index: 1 };
  await rejects(client.press({ ...control, ...{ x: 1, y: 1 } }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.click({ ...control, x: 1, y: 2 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.press({ observation } as never), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.perform_action({ ...control, action: "AXRaise" as never }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.select_text({ ...control, offset: -1, length: 0 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.select_text({ ...control, offset: 1, length: 0.1 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.press_key({ observation, key: "A" }, { signal: AbortSignal.abort() }), "SKY_CUA_TURN_CANCELLED");
  globalThis.nodeRepl = undefined;
  await rejects(client.type_text({ observation, text: "a" }), "SKY_CUA_INVALID_CONTEXT");
  expect(daemon.requests).toEqual([]);
});

test("an expired or aborted queued call cannot interrupt the active turn or send later", async () => {
  let markStarted!: () => void;
  const started = new Promise<void>(resolve => { markStarted = resolve; });
  let release!: () => void;
  const released = new Promise<void>(resolve => { release = resolve; });
  const client = await start(async ({ request }) => {
    if (request.type === "list_windows") {
      markStarted();
      await released;
      return { type: "list_windows", windows: [], diagnostics: [] };
    }
    if (request.type === "mac_appshot") return shot();
  });
  const listing = client.list_apps();
  await started;
  const controller = new AbortController();
  const aborted = client.press_key({ observation, key: "A" }, { signal: controller.signal });
  controller.abort();
  await rejects(aborted, "SKY_CUA_TURN_CANCELLED");
  globalThis.nodeRepl = { requestMeta: { ...context, deadline_ms: 20 } };
  await rejects(client.type_text({ observation, text: "late" }), "SKY_CUA_DEADLINE_EXCEEDED");
  globalThis.nodeRepl = { requestMeta: context };
  const capture = client.get_app_state({ request_id: "shot", target });
  release();
  expect(await listing).toEqual([]);
  expect((await capture).observation).toEqual(observation);
  expect(daemon.requests.map(r => r.type)).toEqual(["health", "list_windows", "mac_appshot"]);
});

test("capture rejects swapped window and session, action preserves foreground diagnostics", async () => {
  let shots = 0;
  const client = await start(({ request }) => {
    if (request.type === "mac_appshot") return shot(++shots === 1 ?
      { window_id: "35" } : { action_snapshot: { snapshot_id: "ok", session_id: "other" } });
    if (request.type === "mac_action") return {
      type: "mac_action", ...context, snapshot_id: "state",
      outcome: { code: "Completed", success: true, message: "sent", diagnostics: [
        { code: "ProcessTargetedInputUnavailable", message: "foreground" }
      ] }
    };
    return undefined;
  });
  for (let i = 0; i < 2; i++) {
    await rejects(client.appshot_capture({ request_id: "shot", target }), "SKY_CUA_INVALID_REQUEST");
  }
  expect((await client.move({ observation, x: 1, y: 3 })).diagnostics[0]?.code).toBe("ProcessTargetedInputUnavailable");
});

test("native v1 errors omit both IDs, and a conflicting ID never counts as a refusal", async () => {
  let native = true;
  const client = await start(({ request }) => request.type === "mac_action" ? {
    type: "error", code: "PermissionRequired", message: "Accessibility",
    ...(native ? {} : { ...context, turn_id: "different" })
  } : undefined);
  const err = await client.press_key({ observation, key: "k" }).catch((e: unknown) => e);
  if (!(err instanceof SkyCuaError)) throw new Error("expected permission error");
  expect(err.code).toBe("PermissionRequired");
  expect(err.session_id).toBe(context.session_id);
  expect(err.turn_id).toBe(context.turn_id);
  expect(err.retry).toBe("never");
  native = false;
  await rejects(client.press_key({ observation, key: "k" }), "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
  expect(daemon.requests.map(r => r.type)).toEqual(["health", "mac_action", "mac_action"]);
});

for (const code of ["PermissionRequired", "SnapshotStale", "SKY_CUA_DEADLINE_EXCEEDED"] as const) {
  test("Mac action treats " + code + " as terminal even if the daemon suggests retry", async () => {
    const client = await start(({ request }) => request.type === "mac_action" ? {
      type: "error", ...context, code, message: "fixture", retry: "safe_after_reconnect"
    } : undefined);
    await rejects(client.press_key({ observation, key: "A" }), code);
    expect(daemon.requests.map(r => r.type)).toEqual(["health", "mac_action"]);
  });
}

test("a lost indexed press reply is uncertain and never replayed", async () => {
  const client = await start(({ request, socket }) => {
    if (request.type !== "mac_action") return undefined;
    socket.destroy();
    return new Promise<undefined>(() => {});
  });
  await rejects(client.press({ observation, element_index: 0 }), "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
  expect(daemon.requests.map(r => r.type)).toEqual(["health", "mac_action"]);
});

for (const failure of ["lost reply", "wrong reply", "malformed", "cancel", "deadline"]) {
  test("Mac action is never replayed after write with " + failure, async () => {
    const controller = new AbortController();
    const client = await start(({ request, socket }) => {
      if (request.type !== "mac_action") return undefined;
      if (failure === "wrong reply") return { type: "mac_action", ...context, snapshot_id: "other",
        outcome: { success: true, code: "Completed", message: "test", diagnostics: [] } };
      if (failure === "malformed") socket.write("invalid\n");
      if (failure === "lost reply") socket.destroy();
      if (failure === "cancel") controller.abort();
      return new Promise<undefined>(() => {});
    });
    if (failure === "deadline") globalThis.nodeRepl = { requestMeta: { ...context, deadline_ms: 75 } };
    await rejects(client.type_text({ observation, text: "x" }, { signal: controller.signal }), "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
    expect(daemon.requests.map(r => r.type)).toEqual(
      failure === "deadline" || failure === "cancel" ? ["health", "mac_action", "cancel_turn"] : ["health", "mac_action"]
    );
  });
}

for (const kind of ["mac_appshot", "mac_action"] as const) {
  test("cancel drains " + kind + " before same-cell reobservation", async () => {
    const controller = new AbortController();
    let pending = false;
    let first = true;
    const client = await start(async ({ request }) => {
      if (first && request.type === kind) {
        first = false;
        pending = true;
        controller.abort();
        await new Promise<void>(resolve => setTimeout(resolve, 125));
        pending = false;
        return { type: "error", code: "SKY_CUA_TURN_CANCELLED", message: "released" };
      }
      if (request.type === "mac_appshot") {
        if (pending) return { type: "error", code: "SKY_CUA_DUPLICATE_ACTIVE_TURN", message: "still cleaning up" };
        return shot();
      }
    });
    const options = { signal: controller.signal };
    const call = kind === "mac_action" ? client.press_key({ observation, key: "k" }, options)
      : client.get_app_state({ request_id: "shot", target }, options);
    await rejects(call, kind === "mac_action" ? "SKY_CUA_ACTION_OUTCOME_UNKNOWN" : "SKY_CUA_TURN_CANCELLED");
    const fresh = await client.get_app_state({ request_id: "shot", target });
    expect(fresh.observation).toEqual(observation);
    expect(daemon.requests.map(r => r.type)).toEqual(["health", kind, "cancel_turn", "mac_appshot"]);
  });
}

test("a control request that beats registration closes the Mac dispatch socket", async () => {
  const controller = new AbortController();
  let disconnected = false;
  const client = await start(({ request, socket }) => {
    if (request.type === "mac_action") {
      socket.on("close", () => { disconnected = true; });
      controller.abort();
      return new Promise<undefined>(() => {});
    }
    if (request.type === "cancel_turn") return {
      type: "cancel_turn", ok: true, ...context, status: "not_found"
    };
  });
  await rejects(client.press_key({ observation, key: "k" }, { signal: controller.signal }), "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
  await new Promise<void>(resolve => setTimeout(resolve, 75));
  expect(disconnected).toBe(true);
});

test("strict actions require support on the dispatch socket and never silently downgrade", async () => {
  let supported = true;
  const client = await start(({ request }) => {
    if (request.type === "health" && !supported) return {
      type: "health", ok: true, service_socket: path, service_version: "0.1.0", protocol_version: 1,
      capabilities: SERVICE_PROTOCOL.mac.capabilities.filter(c => c !== "mac.background_only.v1")
    };
    if (request.type === "mac_action" && request.background_only) return {
      type: "error", ok: false, code: "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE", message: "no safe route"
    };
    return undefined;
  });
  const strict = { observation, background_only: true };
  await rejects(client.activate_window(strict), "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE");
  await rejects(client.perform_secondary_action({ ...strict, x: 1, y: 1 }), "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE");
  await rejects(client.set_value({ ...strict, element_index: 1, value: "30" }), "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE");
  expect(daemon.requests.slice(1).every(r => r.type === "mac_action" && r.background_only === true)).toBe(true);
  supported = false;
  await disconnectPeer(0);
  await rejects(client.move({ ...strict, x: 1, y: 1 }), "SKY_CUA_CAPABILITY_MISSING");
  // A non-enumerable policy is still a property of the caller's input.
  const secondary = Object.defineProperty({ observation, x: 1, y: 1 }, "background_only", { value: true });
  await rejects(client.perform_secondary_action(secondary), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.activate_window({ observation, background_only: "true" as never }), "SKY_CUA_INVALID_ARGUMENT");
  expect(daemon.requests.map(r => r.type)).toEqual(["health", "mac_action", "mac_action", "mac_action", "health"]);
  await client.activate_window({ observation, background_only: false });
  expect(daemon.requests.at(-1)).toEqual(SERVICE_PROTOCOL.mac.requests.activate_window);

  // The old peer's missing capability must not outlive its socket.
  supported = true;
  await disconnectPeer(1);
  await rejects(client.activate_window(strict), "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE");
  expect(daemon.requests.slice(-2)).toEqual([
    { type: "health" }, { ...SERVICE_PROTOCOL.mac.requests.activate_window, background_only: true }
  ]);
  expect(daemon.connectionIds.length).toBe(3);
});

const press = { observation, element_index: 1, effect: SERVICE_PROTOCOL.mac.requests.checked_press.effect };

test("a missing effect capability never downgrades or sends input", async () => {
  const client = await start(({ request }) => request.type === "health" ? {
    type: "health", ok: true, service_socket: path, service_version: "0.1.0", protocol_version: 1,
    capabilities: SERVICE_PROTOCOL.mac.capabilities.filter(c => c !== "mac.effect.v1")
  } : undefined);
  for (const effect of [null, { kind: "script", expected: "ok" }, { kind: "window_title", expected: "é".repeat(129) }]) {
    await rejects(client.press({ ...press, effect } as never), "SKY_CUA_INVALID_ARGUMENT");
  }
  expect(daemon.requests).toEqual([]);
  await rejects(client.press(press), "SKY_CUA_CAPABILITY_MISSING");
  expect(daemon.requests.map(r => r.type)).toEqual(["health"]);
});

test("inconsistent evidence after dispatch is unknown and never repeated", async () => {
  const receipt = SERVICE_PROTOCOL.mac.receipt;
  const malformed = [
    { effect: receipt, code: "SKY_CUA_ACTION_OUTCOME_UNKNOWN" },
    { effect: { ...receipt, expected: "unexpected" } },
    { effect: { ...receipt, reads: 2 ** 32 } },
    { effect: { ...receipt, fallback_reads: receipt.reads + 1 } },
    { effect: { ...receipt, possible_write: false } },
    { effect: undefined }
  ];
  let count = 0;
  const client = await start(({ request }) => {
    if (request.type !== "mac_action") return undefined;
    const { effect, code } = malformed[count++]!;
    return {
      type: "mac_action", ...context, snapshot_id: observation.snapshot_id, effect,
      outcome: { success: true, message: "verified", code: code ?? "Completed", diagnostics: [] }
    } as ServiceResponse;
  });
  for (const _ of malformed) await rejects(client.press(press), "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
  expect(count).toBe(malformed.length);
});

test("only implicit pacing on a negotiated effect is omitted", async () => {
  const dwell: number[] = [];
  await start(({ request }) => {
    if (request.type !== "mac_action") return undefined;
    dwell.push(request.post_action_sleep_ms);
    return {
      type: "mac_action", ...context, snapshot_id: observation.snapshot_id,
      ...(request.effect && { effect: SERVICE_PROTOCOL.mac.receipt }),
      outcome: { success: true, message: "fixture", code: "Completed", diagnostics: [] }
    };
  });
  for (const implicitMacDwell of [true, false]) {
    const client = createMacClient({ target: "mac", post_action_sleep_ms: 100, mouse_size_px: 12, implicitMacDwell });
    await client.press(press);
    await client.press({ observation, element_index: 1 });
  }
  expect(dwell).toEqual([0, 100, 100, 100]);
});

test("an observation status reaches the caller and never changes the action handle", async () => {
  const statuses: MacAppShot["observation"][] = [
    { confidence: "unverified", reuse: "read_only", causes: ["frame_fence_unavailable", "semantics_partial"], rejected: ["window_changed"] },
    { confidence: "verified", reuse: "revalidate" },
    undefined
  ];
  let index = 0;
  const client = await start(({ request }) =>
    request.type === "mac_appshot" ? shot({ observation: statuses[index] }) : undefined);
  for (; index < statuses.length; index++) {
    const result = await client.appshot_capture({ request_id: "shot", target });
    expect(result.appshot.observation).toEqual(statuses[index]!);
    expect(result.observation).toEqual(observation);
  }
});
