import { afterEach, expect, test } from "bun:test";
import { SkyCuaError } from "../src/errors";
import {
  MAC_GUIDANCE_V1,
  SERVICE_PROTOCOL,
  type CuaJsCapability,
  type MacGuidanceAction,
  type MacGuidanceMark,
  type MacGuidanceResult,
  type ServiceResponse
} from "../src/protocol/generated";
import { createMacClient } from "../src/targets/mac";
import { FakeDaemon, type FakeDaemonOptions } from "./fake-daemon/fake-daemon";

const path = `/tmp/sky-mac-guidance-${process.pid}.sock`;
const context = { session_id: "s-gd", turn_id: "t-gd" };
const previous = process.env.SKY_CUA_SERVICE_SOCKET_PATH;
const SESSION = "0123456789abcdef0123456789abcdef";
const TOKEN = "gd-secret-token";
let daemon: FakeDaemon | undefined;

async function start(
  onRequest?: FakeDaemonOptions["onRequest"],
  capabilities: CuaJsCapability[] = [...SERVICE_PROTOCOL.mac.capabilities, MAC_GUIDANCE_V1]
) {
  process.env.SKY_CUA_SERVICE_SOCKET_PATH = path;
  globalThis.nodeRepl = { requestMeta: context };
  daemon = new FakeDaemon(path, { defaultHealth: { capabilities }, onRequest });
  await daemon.start();
  return createMacClient({ target: "mac", post_action_sleep_ms: 0, mouse_size_px: 12 });
}

afterEach(async () => {
  globalThis.nodeRepl = undefined;
  if (previous === undefined) delete process.env.SKY_CUA_SERVICE_SOCKET_PATH;
  else process.env.SKY_CUA_SERVICE_SOCKET_PATH = previous;
  await daemon?.close();
  daemon = undefined;
});

async function rejects(call: Promise<unknown>, code: string): Promise<SkyCuaError> {
  const err = await call.catch((e: unknown) => e);
  if (!(err instanceof SkyCuaError)) throw new Error("expected SkyCuaError, got " + String(err));
  expect(err.code).toBe(code);
  return err;
}

function guidanceRequests(): MacGuidanceAction[] {
  return (daemon?.requests ?? []).flatMap(r => (r.type === "mac_guidance" ? [r.action] : []));
}

function result(op: MacGuidanceResult["op"], marks: MacGuidanceMark[], extra: Partial<MacGuidanceResult> = {}): MacGuidanceResult {
  return {
    op,
    accepted: true,
    session_id: SESSION,
    capture_protection: "window_server_exclusion",
    host: {
      available: true,
      visible_overlay: marks.length > 0,
      click_through: true,
      capture_hidden: false,
      screen_locked: false,
      permission_lost: false,
      reduced_motion: false,
      active_mark_count: marks.length
    },
    marks,
    timing: { service_us: 120, host_round_trip_us: 80 },
    diagnostics: [],
    ...extra
  };
}

// Minimal stateful stand-in for the service guidance store.
function guidanceService(): FakeDaemonOptions["onRequest"] {
  const marks = new Map<string, MacGuidanceMark>();
  let generation = 1;
  let open = false;
  return ({ request }) => {
    if (request.type !== "mac_guidance") return undefined;
    const action = request.action;
    const reply = (value: MacGuidanceResult): ServiceResponse => ({
      type: "mac_guidance",
      session_id: request.context.session_id,
      turn_id: request.context.turn_id,
      result: value
    });
    if (action.op === "open") {
      open = true;
      return reply(result("open", [], { caller_token: TOKEN, generation }));
    }
    if (action.op === "status" && action.session_id === undefined) {
      return reply(result("status", []));
    }
    if (!open || !("caller_token" in action) || action.caller_token !== TOKEN || action.session_id !== SESSION) {
      return { type: "error", code: "SKY_CUA_GUIDANCE_NOT_OWNER", message: "caller does not own this guidance session" };
    }
    switch (action.op) {
      case "upsert":
        generation = action.generation ?? generation;
        marks.set(action.mark.id, {
          id: action.mark.id,
          generation,
          kind: action.mark.geometry.kind,
          authority: "guide_only",
          visible: true,
          expires_at_ms: 1_000_000
        });
        return reply(result("upsert", [...marks.values()], {
          generation,
          timing: { service_us: 150, presented: action.wait_ms !== undefined, present_us: 900 }
        }));
      case "pending_decision":
        marks.set(action.mark_id, {
          id: action.mark_id,
          generation,
          kind: "pending_decision",
          authority: "pending_decision_feedback_only",
          visible: true,
          decision_id: action.decision_id,
          expires_at_ms: 1_000_000
        });
        return reply(result("pending_decision", [...marks.values()], { generation }));
      case "resolve_decision":
        for (const [id, mark] of marks) if (mark.decision_id === action.decision_id) marks.delete(id);
        return reply(result("resolve_decision", [...marks.values()], { generation }));
      case "remove":
        marks.delete(action.mark_id);
        return reply(result("remove", [...marks.values()], { generation }));
      case "status":
        return reply(result("status", [...marks.values()], { generation }));
      case "clear_session":
      case "clear_all":
        marks.clear();
        return reply(result(action.op, [], { generation }));
      case "close":
        marks.clear();
        open = false;
        return reply(result("close", []));
    }
  };
}

test("openGuidance round trip: open, upsert, pending decision, status, clear, close", async () => {
  const client = await start(guidanceService());

  const guide = await client.openGuidance({ idle_ttl_ms: 60_000 });
  expect(guide.session_id).toBe(SESSION);
  expect(guide.caller_token).toBe(TOKEN);
  expect(guide.initial.op).toBe("open");

  const upserted = await guide.upsert({
    mark: {
      id: "step-1",
      geometry: { kind: "halo", center: { x: 400, y: 300 }, radius_px: 24 },
      tone: "guide",
      ttl_ms: 15_000
    },
    generation: 2,
    wait_ms: 500
  });
  expect(upserted.marks.map(m => m.id)).toEqual(["step-1"]);
  expect(upserted.marks[0]!.authority).toBe("guide_only");
  expect(upserted.timing.presented).toBe(true);

  await guide.pendingDecision({
    mark_id: "approve-send",
    decision_id: "d-1",
    bounds: { x: 10, y: 20, width: 80, height: 24 },
    action_hint: "Send"
  });
  const status = await guide.status();
  expect(status.marks.map(m => m.kind).sort()).toEqual(["halo", "pending_decision"]);
  expect(guide.state).toBe(status);

  const resolved = await guide.resolveDecision({ decision_id: "d-1", outcome: "approved" });
  expect(resolved.marks.map(m => m.id)).toEqual(["step-1"]);

  await guide.remove({ mark_id: "step-1" });
  const cleared = await guide.clearSession({ wait_ms: 100 });
  expect(cleared.marks).toEqual([]);
  await guide.clearAll();
  const closed = await guide.close();
  expect(closed.op).toBe("close");

  const actions = guidanceRequests();
  expect(actions.map(a => a.op)).toEqual([
    "open", "upsert", "pending_decision", "status", "resolve_decision", "remove", "clear_session", "clear_all", "close"
  ]);
  expect(actions[0]).toEqual({ op: "open", idle_ttl_ms: 60_000 });
  // Every post-open request carries the session owner pair; scope stays service-owned.
  for (const action of actions.slice(1)) {
    expect("session_id" in action && action.session_id).toBe(SESSION);
    expect("caller_token" in action && action.caller_token).toBe(TOKEN);
  }
  expect(actions[1]).toEqual({
    op: "upsert",
    session_id: SESSION,
    caller_token: TOKEN,
    mark: {
      id: "step-1",
      geometry: { kind: "halo", center: { x: 400, y: 300 }, radius_px: 24 },
      tone: "guide",
      ttl_ms: 15_000
    },
    generation: 2,
    wait_ms: 500
  });
});

test("an older daemon without mac.guidance.v1 refuses before the request is sent", async () => {
  const client = await start(undefined, [...SERVICE_PROTOCOL.mac.capabilities]);
  const err = await rejects(client.openGuidance(), "SKY_CUA_CAPABILITY_MISSING");
  expect(err.message.includes(MAC_GUIDANCE_V1)).toBe(true);
  expect(daemon!.requests.map(r => r.type)).toEqual(["health"]);
});

test("a daemon downgrade across reconnect refuses later guidance calls", async () => {
  let supported = true;
  const service = guidanceService();
  const client = await start((input) => {
    if (input.request.type === "health" && !supported) {
      return {
        type: "health",
        ok: true,
        service_socket: path,
        service_version: "0.1.0",
        protocol_version: 1,
        capabilities: [...SERVICE_PROTOCOL.mac.capabilities]
      };
    }
    return service!(input);
  });
  const guide = await client.openGuidance();
  supported = false;
  const socket = daemon!.connectionIds[0]!;
  const closed = new Promise<void>(resolve => socket.once("close", () => resolve()));
  socket.destroy();
  await closed;
  await new Promise(resolve => setTimeout(resolve, 10));
  await rejects(guide.status(), "SKY_CUA_CAPABILITY_MISSING");
  expect(guidanceRequests().map(a => a.op)).toEqual(["open"]);
});

test("client-side validation rejects out-of-contract input before any write", async () => {
  const client = await start(guidanceService());
  await rejects(client.openGuidance({ idle_ttl_ms: 10 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.openGuidance({ idle_ttl_ms: 3_600_001 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.openGuidance({ bogus: 1 } as never), "SKY_CUA_INVALID_ARGUMENT");
  expect(daemon!.requests).toEqual([]);

  const guide = await client.openGuidance();
  const sent = daemon!.requests.length;
  const point = { kind: "point", position: { x: 1, y: 1 } } as const;
  const invalid: Array<Promise<unknown>> = [
    guide.upsert({ mark: { id: "x".repeat(64), geometry: point } }),
    guide.upsert({ mark: { id: " padded", geometry: point } }),
    guide.upsert({ mark: { id: "bell\u0007", geometry: point } }),
    guide.upsert({ mark: { id: "ok", geometry: point }, wait_ms: 2_001 }),
    guide.upsert({ mark: { id: "ok", geometry: point }, generation: 0 }),
    guide.upsert({ mark: { id: "ok", geometry: point, ttl_ms: 60_001 } }),
    guide.upsert({ mark: { id: "ok", geometry: point, ttl_ms: 50 } }),
    guide.upsert({ mark: { id: "ok", geometry: { kind: "sparkle" } as never } }),
    guide.upsert({ mark: { id: "ok", geometry: point, tone: "agent_pink" as never } }),
    // Scope and authority are service-owned; a caller cannot smuggle them in.
    guide.upsert({ mark: { id: "ok", geometry: point, scope: { session_id: "other", generation: 1 } } as never }),
    guide.upsert({ mark: { id: "ok", geometry: point, authority: "guide_only" } as never }),
    guide.remove({ mark_id: "" }),
    guide.pendingDecision({ mark_id: "p", decision_id: "d", bounds: { x: 0, y: 0, width: 0, height: 10 } }),
    guide.pendingDecision({ mark_id: "p", decision_id: "d", bounds: { x: 0, y: 0, width: 5, height: 5 }, ttl_ms: 30_001 }),
    guide.resolveDecision({ decision_id: "d", outcome: "maybe" as never }),
    guide.clearSession({ wait_ms: 5_000 }),
    guide.close({ wait_ms: -1 })
  ];
  for (const call of invalid) await rejects(call, "SKY_CUA_INVALID_ARGUMENT");
  expect(daemon!.requests.length).toBe(sent);

  // The 63-byte boundary is accepted, measured in UTF-8 bytes.
  await guide.upsert({ mark: { id: "x".repeat(63), geometry: point }, wait_ms: 2_000 });
  await rejects(guide.upsert({ mark: { id: "é".repeat(32), geometry: point } }), "SKY_CUA_INVALID_ARGUMENT");
});

test("a guide-only client works with only mac.guidance.v1 advertised and aborts without cancel_turn", async () => {
  const guideOnly: CuaJsCapability[] = [MAC_GUIDANCE_V1];
  let releasePending: (() => void) | undefined;
  let pendingArrived: (() => void) | undefined;
  const arrived = new Promise<void>(resolve => { pendingArrived = resolve; });
  const base = guidanceService();
  const client = await start((input) => {
    if (input.request.type === "mac_guidance" && input.request.action.op === "status") {
      pendingArrived?.();
      return new Promise(resolve => {
        releasePending = () => resolve(base!(input));
      });
    }
    return base!(input);
  }, guideOnly);
  const guide = await client.openGuidance();
  const upserted = await guide.upsert({
    mark: { id: "hint", geometry: { kind: "label", position: { x: 5, y: 5 }, text: "Click Save" } }
  });
  expect(upserted.accepted).toBe(true);

  // Aborting against a guide-only daemon without turn.cancel drops cleanly and
  // never sends an unsupported cancel_turn RPC.
  const controller = new AbortController();
  const pendingStatus = guide.status({ signal: controller.signal });
  await arrived;
  controller.abort();
  await rejects(pendingStatus, "SKY_CUA_TURN_CANCELLED");
  releasePending?.();
  expect(daemon!.requests.some(r => r.type === "cancel_turn")).toBe(false);

  // Subsequent calls reconnect cleanly.
  await guide.close();

  // Input stays refused on the same daemon: guidance grants no input authority.
  await rejects(
    client.click({ observation: { window_id: "34", pid: 77, appshot_id: "a", snapshot_id: "s" }, x: 1, y: 1 }),
    "SKY_CUA_CAPABILITY_MISSING"
  );
  expect(daemon!.requests.some(r => r.type === "mac_action")).toBe(false);
});

test("aborting guidance sends cancel_turn and preserves the shared socket when turn.cancel is advertised", async () => {
  let pendingReply: ((value: ServiceResponse | undefined) => void) | undefined;
  let statusArrived: (() => void) | undefined;
  const arrived = new Promise<void>(resolve => { statusArrived = resolve; });
  const base = guidanceService();
  const client = await start((input) => {
    if (input.request.type === "cancel_turn") {
      pendingReply?.({
        type: "error",
        code: "SKY_CUA_TURN_CANCELLED",
        message: "guidance request cancelled",
        session_id: input.request.session_id,
        turn_id: input.request.turn_id,
        retry: "never"
      });
      return {
        type: "cancel_turn",
        ok: true,
        session_id: input.request.session_id,
        turn_id: input.request.turn_id,
        status: "cancel_requested"
      };
    }
    if (input.request.type === "mac_guidance" && input.request.action.op === "status") {
      statusArrived?.();
      return new Promise(resolve => {
        pendingReply = resolve;
      });
    }
    return base!(input);
  }, [MAC_GUIDANCE_V1, "turn.cancel"]);

  const guide = await client.openGuidance();
  const initialActionSocket = daemon!.connectionIds[0]!;
  let actionSocketClosed = false;
  initialActionSocket.once("close", () => { actionSocketClosed = true; });
  const controller = new AbortController();
  const inFlight = guide.status({ signal: controller.signal });
  await arrived;
  controller.abort();
  await rejects(inFlight, "SKY_CUA_TURN_CANCELLED");
  expect(daemon!.requests.some(r => r.type === "cancel_turn")).toBe(true);

  // The original action socket remained open and reusable after CancelTurn.
  await guide.close();
  expect(actionSocketClosed).toBe(false);
  expect(daemon!.requests.filter(r => r.type === "health").length).toBe(1);
});

test("service ownership errors surface with their code and never retry", async () => {
  const client = await start(({ request }) => {
    if (request.type !== "mac_guidance") return undefined;
    if (request.action.op === "open") {
      return {
        type: "mac_guidance",
        ...context,
        result: result("open", [], { caller_token: TOKEN })
      };
    }
    return { type: "error", code: "SKY_CUA_GUIDANCE_UNKNOWN_SESSION", message: "guidance session expired" };
  });
  const guide = await client.openGuidance();
  const err = await rejects(guide.status(), "SKY_CUA_GUIDANCE_UNKNOWN_SESSION");
  expect(err.retry).toBe("never");
  expect(guidanceRequests().map(a => a.op)).toEqual(["open", "status"]);
});

test("a mismatched reply op is rejected", async () => {
  const client = await start(({ request }) => {
    if (request.type !== "mac_guidance") return undefined;
    return {
      type: "mac_guidance",
      ...context,
      result: result(request.action.op === "open" ? "status" : "open", [], { caller_token: TOKEN })
    };
  });
  await rejects(client.openGuidance(), "SKY_CUA_INVALID_REQUEST");
});
