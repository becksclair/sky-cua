import { afterEach, expect } from "bun:test";
import { SkyCuaError } from "../src/errors";
import { SERVICE_PROTOCOL, type CuaJsCapability } from "../src/protocol/generated";
import { createMacClient } from "../src/targets/mac";
import { FakeDaemon, type FakeDaemonOptions } from "./fake-daemon/fake-daemon";

/**
 * A fake service on its own socket for one test file. `start` launches a daemon
 * and returns a client for it; the environment and the daemon are reset after
 * each test.
 */
export class MacService {
  readonly path: string;
  private readonly previous = process.env.SKY_CUA_SERVICE_SOCKET_PATH;
  private running: FakeDaemon | undefined;

  constructor(name: string, private readonly context: { session_id: string; turn_id: string }) {
    this.path = `/tmp/sky-mac-${name}-${process.pid}.sock`;
    afterEach(async () => {
      globalThis.nodeRepl = undefined;
      if (this.previous === undefined) delete process.env.SKY_CUA_SERVICE_SOCKET_PATH;
      else process.env.SKY_CUA_SERVICE_SOCKET_PATH = this.previous;
      await this.running?.close();
      this.running = undefined;
    });
  }

  get daemon(): FakeDaemon {
    if (this.running === undefined) throw new Error("the fake daemon is not running");
    return this.running;
  }

  async start(
    onRequest?: FakeDaemonOptions["onRequest"],
    capabilities: CuaJsCapability[] = [...SERVICE_PROTOCOL.mac.capabilities]
  ) {
    process.env.SKY_CUA_SERVICE_SOCKET_PATH = this.path;
    globalThis.nodeRepl = { requestMeta: this.context };
    this.running = new FakeDaemon(this.path, { defaultHealth: { capabilities }, onRequest });
    await this.running.start();
    return createMacClient({ target: "mac", post_action_sleep_ms: 0, mouse_size_px: 12 });
  }

  async disconnectPeer(index: number): Promise<void> {
    const socket = this.daemon.connectionIds[index]!;
    const closed = new Promise<void>(resolve => socket.once("close", () => resolve()));
    socket.destroy();
    await closed;
    // Let the client process the other end's close event.
    await new Promise(resolve => setTimeout(resolve, 10));
  }
}

export async function rejects(call: Promise<unknown>, code: string): Promise<SkyCuaError> {
  const err = await call.catch((e: unknown) => e);
  if (!(err instanceof SkyCuaError)) throw new Error("expected SkyCuaError, got " + String(err));
  expect(err.code).toBe(code);
  return err;
}

export async function rejectsForGood(call: Promise<unknown>, code: string): Promise<void> {
  expect((await rejects(call, code)).retry).toBe("never");
}
