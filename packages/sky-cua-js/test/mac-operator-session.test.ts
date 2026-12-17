import { afterEach, expect, test } from "bun:test";
import { SkyCuaError } from "../src/errors";
import {
  SERVICE_PROTOCOL,
  type OperatorSessionResult,
  type ServiceResponse
} from "../src/protocol/generated";
import { createMacClient } from "../src/targets/mac";
import { FakeDaemon, type FakeDaemonOptions } from "./fake-daemon/fake-daemon";

const path = `/tmp/sky-mac-op-${process.pid}.sock`;
const target = { window_id: "34", pid: 77 };
const context = { session_id: "s-op", turn_id: "t-op" };
const previous = process.env.SKY_CUA_SERVICE_SOCKET_PATH;
let daemon: FakeDaemon;

async function start(onRequest?: FakeDaemonOptions["onRequest"]) {
  process.env.SKY_CUA_SERVICE_SOCKET_PATH = path;
  globalThis.nodeRepl = { requestMeta: context };
  daemon = new FakeDaemon(path, {
    defaultHealth: { capabilities: [...SERVICE_PROTOCOL.mac.capabilities] },
    onRequest
  });
  await daemon.start();
  return createMacClient({ target: "mac", post_action_sleep_ms: 0, mouse_size_px: 12 });
}

async function disconnectPeer(index: number) {
  const socket = daemon.connectionIds[index]!;
  const closed = new Promise<void>(resolve => socket.once("close", () => resolve()));
  socket.destroy();
  await closed;
  await new Promise(resolve => setTimeout(resolve, 10));
}

afterEach(async () => {
  globalThis.nodeRepl = undefined;
  if (previous === undefined) delete process.env.SKY_CUA_SERVICE_SOCKET_PATH;
  else process.env.SKY_CUA_SERVICE_SOCKET_PATH = previous;
  await daemon.close();
});

async function rejects(call: Promise<unknown>, code: string): Promise<void> {
  const err = await call.catch((e: unknown) => e);
  if (!(err instanceof SkyCuaError)) throw new Error("expected SkyCuaError, got " + String(err));
  expect(err.code).toBe(code);
  expect(err.retry).toBe("never");
}

function opResult(overrides: Partial<OperatorSessionResult> = {}): OperatorSessionResult {
  return {
    session_id: "op-1",
    mode: "full",
    phase: "ready",
    basis: { observation: 1, intent: 0, control: 1 },
    window: target,
    snapshot_id: "snap-1",
    appshot_id: "shot-1",
    early_read_holds: true,
    controls: {
      window_title: "Start",
      controls: [
        {
          element_index: 0,
          role: "button",
          name: "North",
          state_flags: ["enabled"],
          semantic_actions: ["click"]
        }
      ]
    },
    events: [],
    last_seq: 3,
    missed_events: 0,
    ...overrides
  };
}

function opResponse(result: OperatorSessionResult): ServiceResponse {
  return {
    type: "mac_operator_session",
    session_id: context.session_id,
    turn_id: context.turn_id,
    result
  };
}

test("openOperatorSession full lifecycle: poll, propose, revise, cancel, pause, resume, close", async () => {
  const client = await start(({ request }) => {
    if (request.type !== "mac_operator_session") return undefined;
    switch (request.action.op) {
      case "open":
        return opResponse(opResult({ caller_token: "tok-secret" }));
      case "poll":
        return opResponse(opResult({ last_seq: 4 }));
      case "propose":
        return opResponse(
          opResult({
            last_seq: 6,
            propose: {
              command_id: request.action.command.id,
              status: "verified",
              verified: [
                {
                  id: 1,
                  elapsed_us: 4200,
                  effect: { outcome: "verified", possible_write: true, revision: 1, reads: 1, fallback_reads: 0 }
                }
              ],
              skipped: []
            }
          })
        );
      case "revise":
        return opResponse(opResult({ basis: { observation: 1, intent: 1, control: 1 }, last_seq: 7 }));
      case "cancel":
        return opResponse(opResult({ last_seq: 8 }));
      case "pause":
        return opResponse(opResult({ phase: "paused", basis: { observation: 1, intent: 1, control: 2 }, last_seq: 9 }));
      case "resume":
        return opResponse(opResult({ phase: "ready", basis: { observation: 2, intent: 1, control: 3 }, last_seq: 11 }));
      case "close":
        return opResponse(opResult({ phase: "closed", last_seq: 12 }));
    }
  });

  const session = await client.openOperatorSession({ target, ttl_ms: 60_000, wait_ms: 1_000 });
  expect(session.session_id).toBe("op-1");
  expect(session.caller_token).toBe("tok-secret");
  expect(session.phase).toBe("ready");

  const polled = await session.poll({ wait_ms: 500 });
  expect(polled.last_seq).toBe(4);
  expect(session.last_seq).toBe(4);

  const proposed = await session.propose({
    command: {
      id: 1,
      basis: session.basis,
      plan: {
        kind: "press",
        window: target,
        snapshot_id: "snap-1",
        step: { id: 1, element_index: 0, effect: { kind: "window_title", expected: "North" } }
      }
    }
  });
  expect(proposed.propose?.status).toBe("verified");
  expect(proposed.propose?.verified.length).toBe(1);

  await session.revise();
  expect(session.basis.intent).toBe(1);

  await session.cancel(1);

  await session.pause();
  expect(session.phase).toBe("paused");

  await session.resume({ settle_ms: 300, wait_ms: 1_000 });
  expect(session.phase).toBe("ready");
  expect(session.basis.control).toBe(3);

  const closed = await session.close();
  expect(closed.phase).toBe("closed");

  const ops = daemon.requests
    .filter(r => r.type === "mac_operator_session")
    .map(r => (r.type === "mac_operator_session" ? r.action.op : ""));
  expect(ops).toEqual(["open", "poll", "propose", "revise", "cancel", "pause", "resume", "close"]);
});

test("negotiates mac.operator_session.v1 and mac.compact_map.v1 including after reconnect to older daemon", async () => {
  let supported = true;
  const client = await start(({ request }) => {
    if (request.type === "health" && !supported) {
      return {
        type: "health",
        ok: true,
        service_socket: path,
        service_version: "0.1.0",
        protocol_version: 1,
        capabilities: SERVICE_PROTOCOL.mac.capabilities.filter(
          c => c !== "mac.operator_session.v1" && c !== "mac.compact_map.v1"
        )
      };
    }
    if (request.type === "mac_operator_session" && request.action.op === "open") {
      return opResponse(opResult({ caller_token: "tok-1" }));
    }
    if (request.type === "mac_compact_map") {
      return {
        type: "mac_compact_map",
        ...context,
        window: target,
        update: { kind: "reset", revision: 1 },
        ax_round_trips: 1
      };
    }
    return undefined;
  });

  const map = await client.compactMap({ target, options: { max_elements: 32 } });
  expect(map.window).toEqual(target);
  expect(map.ax_round_trips).toBe(1);

  const session = await client.openOperatorSession({ target });

  // Simulate daemon downgrade across reconnect.
  supported = false;
  await disconnectPeer(0);
  await rejects(session.poll(), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.openOperatorSession({ frontmost: true }), "SKY_CUA_CAPABILITY_MISSING");
  await rejects(client.compactMap({ frontmost: true }), "SKY_CUA_CAPABILITY_MISSING");
});

test("surfaces foreign error, stale refusal, read_only refusal, and verified prefix on partial failure without splitting", async () => {
  let proposeCalls = 0;
  const client = await start(({ request }) => {
    if (request.type !== "mac_operator_session") return undefined;
    if (request.action.op === "open") {
      return opResponse(opResult({ caller_token: "tok-1", mode: request.action.mode ?? "full" }));
    }
    if (request.action.op === "poll") {
      return {
        type: "error",
        code: "SKY_CUA_OPERATOR_FOREIGN",
        message: "caller_token does not own this operator session"
      };
    }
    if (request.action.op === "propose") {
      proposeCalls += 1;
      if (request.action.command.id === 1) {
        return opResponse(
          opResult({
            propose: {
              command_id: 1,
              status: "refused",
              refusal: "no_grant",
              verified: [],
              skipped: [1]
            }
          })
        );
      }
      if (request.action.command.id === 2) {
        return opResponse(
          opResult({
            propose: {
              command_id: 2,
              status: "refused",
              refusal: "stale",
              verified: [],
              skipped: [1, 2]
            }
          })
        );
      }
      return opResponse(
        opResult({
          propose: {
            command_id: 3,
            status: "cancelled",
            cancel_reason: "refused",
            verified: [
              {
                id: 1,
                elapsed_us: 2100,
                effect: { outcome: "verified", possible_write: true, revision: 2, reads: 1, fallback_reads: 0 }
              },
              {
                id: 2,
                elapsed_us: 2400,
                effect: { outcome: "verified", possible_write: true, revision: 3, reads: 1, fallback_reads: 0 }
              }
            ],
            skipped: [3, 4]
          }
        })
      );
    }
    return undefined;
  });

  const ro = await client.openOperatorSession({ target, mode: "read_only" });
  expect(ro.mode).toBe("read_only");
  const roRefusal = await ro.propose({
    command: {
      id: 1,
      basis: ro.basis,
      plan: {
        kind: "press",
        window: target,
        snapshot_id: "snap-1",
        step: { id: 1, element_index: 0, effect: { kind: "window_title", expected: "Next" } }
      }
    }
  });
  expect(roRefusal.propose?.status).toBe("refused");
  expect(roRefusal.propose?.refusal).toBe("no_grant");

  // Foreign caller error surfaces as SkyCuaError with SKY_CUA_OPERATOR_FOREIGN.
  await rejects(ro.poll(), "SKY_CUA_OPERATOR_FOREIGN");

  // Stale basis refusal.
  const stale = await ro.propose({
    command: {
      id: 2,
      basis: { observation: 0, intent: 0, control: 0 },
      plan: {
        kind: "sequence",
        window: target,
        snapshot_id: "snap-1",
        reversible_presses: ["North", "South"],
        steps: [
          { id: 1, element_index: 0, effect: { kind: "window_title", expected: "North" } },
          { id: 2, element_index: 1, effect: { kind: "window_title", expected: "South" } }
        ]
      }
    }
  });
  expect(stale.propose?.status).toBe("refused");
  expect(stale.propose?.refusal).toBe("stale");

  // Partial failure exposes verified prefix [1, 2] and skipped [3, 4] with exactly 1 RPC (no silent split).
  const beforeCalls = proposeCalls;
  const partial = await ro.propose({
    command: {
      id: 3,
      basis: ro.basis,
      plan: {
        kind: "sequence",
        window: target,
        snapshot_id: "snap-1",
        reversible_presses: ["North", "South", "East", "West"],
        steps: [
          { id: 1, element_index: 0, effect: { kind: "window_title", expected: "North" } },
          { id: 2, element_index: 1, effect: { kind: "window_title", expected: "South" } },
          { id: 3, element_index: 2, effect: { kind: "window_title", expected: "East" } },
          { id: 4, element_index: 3, effect: { kind: "window_title", expected: "West" } }
        ]
      }
    }
  });
  expect(proposeCalls - beforeCalls).toBe(1);
  expect(partial.propose?.status).toBe("cancelled");
  expect(partial.propose?.verified.map(s => s.id)).toEqual([1, 2]);
  expect(partial.propose?.skipped).toEqual([3, 4]);
});

test("cancellation aborts cleanly without leaking into the next cell, and local validation sends nothing", async () => {
  let releaseDelayed: (() => void) | undefined;
  let cellTurn = 0;
  const client = await start(async ({ request }) => {
    if (request.type === "cancel_turn") {
      return {
        type: "cancel_turn",
        ok: true,
        session_id: request.session_id,
        turn_id: request.turn_id,
        status: "cancel_requested"
      };
    }
    if (request.type !== "mac_operator_session") return undefined;
    if (request.action.op === "open") {
      return opResponse(opResult({ caller_token: "tok-1" }));
    }
    if (request.action.op === "poll") {
      cellTurn += 1;
      if (cellTurn === 1) {
        await new Promise<void>(resolve => {
          releaseDelayed = resolve;
        });
        return opResponse(opResult({ last_seq: 99 }));
      }
      return {
        type: "mac_operator_session",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        result: opResult({ last_seq: 42 })
      };
    }
    return undefined;
  });

  // Invalid inputs fail before any socket write.
  await rejects(client.openOperatorSession({}), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.openOperatorSession({ target, frontmost: true }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.openOperatorSession({ target, wait_ms: 5001 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.openOperatorSession({ target, ttl_ms: 50 }), "SKY_CUA_INVALID_ARGUMENT");
  await rejects(client.compactMap({ frontmost: true, options: { max_elements: 0 } }), "SKY_CUA_INVALID_ARGUMENT");
  const aborted = new AbortController();
  aborted.abort();
  await rejects(client.openOperatorSession({ target }, { signal: aborted.signal }), "SKY_CUA_TURN_CANCELLED");
  expect(daemon.requests).toEqual([]);

  // Open, start a slow poll, abort it, then run a fresh cell poll; delayed reply must not leak.
  const session = await client.openOperatorSession({ target });
  const ac = new AbortController();
  const stalled = session.poll({ wait_ms: 5_000 }, { signal: ac.signal });
  await new Promise(resolve => setTimeout(resolve, 20));
  ac.abort();
  await rejects(stalled, "SKY_CUA_TURN_CANCELLED");

  // Unblock the old delayed handler, then issue next cell's poll on a fresh turn_id.
  releaseDelayed?.();
  globalThis.nodeRepl = { requestMeta: { session_id: "s-op", turn_id: "t-next-cell" } };
  const nextCell = await session.poll({ wait_ms: 100 });
  expect(nextCell.last_seq).toBe(42);
});

test("post-write propose abort and deadline report SKY_CUA_ACTION_OUTCOME_UNKNOWN", async () => {
  let releasePropose: (() => void) | undefined;
  const client = await start(async ({ request }) => {
    if (request.type === "cancel_turn") {
      return {
        type: "cancel_turn",
        ok: true,
        session_id: request.session_id,
        turn_id: request.turn_id,
        status: "cancel_requested"
      };
    }
    if (request.type !== "mac_operator_session") return undefined;
    if (request.action.op === "open") {
      return opResponse(opResult({ caller_token: "tok-1" }));
    }
    if (request.action.op === "propose") {
      await new Promise<void>(resolve => {
        releasePropose = resolve;
      });
      return opResponse(opResult({ last_seq: 9 }));
    }
    return undefined;
  });

  const session = await client.openOperatorSession({ target });
  const command = {
    id: 1,
    basis: session.basis,
    plan: {
      kind: "press" as const,
      window: target,
      snapshot_id: "snap-1",
      step: { id: 1, element_index: 0, effect: { kind: "window_title" as const, expected: "North" } }
    }
  };

  // Abort after request write -> SKY_CUA_ACTION_OUTCOME_UNKNOWN (matches mac_action).
  const ac = new AbortController();
  const abortedPropose = session.propose({ command, wait_ms: 5_000 }, { signal: ac.signal });
  await new Promise(resolve => setTimeout(resolve, 20));
  ac.abort();
  await rejects(abortedPropose, "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
  releasePropose?.();

  // Deadline expiry after request write -> SKY_CUA_ACTION_OUTCOME_UNKNOWN.
  globalThis.nodeRepl = { requestMeta: { session_id: "s-op", turn_id: "t-deadline", deadline_ms: 40 } };
  const timedOutPropose = session.propose({ command: { ...command, id: 2 }, wait_ms: 5_000 });
  await rejects(timedOutPropose, "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
  releasePropose?.();
});
