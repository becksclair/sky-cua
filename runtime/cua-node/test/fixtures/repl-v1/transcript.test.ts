import { test } from "bun:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { McpServer } from "../../../src/host/mcp-server.ts";
import { RuntimeManager } from "../../../src/host/runtime-manager.ts";
import { TEST_NODE_PATH } from "../../test-node-path.ts";
import transcript from "./transcript.json";

const { sky, initialize } = transcript;
const identity = { session_id: "s", turn_id: "t" };
const meta = { ...identity, test: 42, "x-codex-turn-metadata": identity };
const event = (hook_event_name: string) => ({ ...identity, hook_event_name });
const text = (value: string) => ({ type: "text", text: value });

async function withHost(hostHooks: boolean, run: (server: McpServer, modules: string) => Promise<void>) {
  const cwd = await mkdtemp(join(tmpdir(), "sky-repl-"));
  const manager = new RuntimeManager({
    nodePath: TEST_NODE_PATH, allowHostNode: true, runtimeMetadata: null, cwd,
    env: { HOME: cwd, TMPDIR: cwd },
  });
  const server = new McpServer({ manager, hostHooks });
  try {
    await run(server, join(cwd, "additional", "node_modules"));
  } finally {
    await server.close();
    await rm(cwd, { force: true, recursive: true });
  }
}

test("v1 discovery pins the comparison, public schemas and host-only cleanup", async () => {
  assert.equal(transcript.version, 1);
  assert.equal(transcript.source, "2026-12-12.md");
  for (const [file, expected] of [
    [transcript.source, transcript.sourceSha256],
    ["repl.contract.json", sky.contractSha256],
  ] as const) {
    const bytes = await readFile(join(import.meta.dir, "../../../contracts", file));
    assert.equal(createHash("sha256").update(bytes).digest("hex"), expected, file);
  }
  for (const hostHooks of [false, true]) {
    await withHost(hostHooks, async (server) => {
      const init = await server.dispatch({ jsonrpc: "2.0", id: 1, method: "initialize", params: initialize });
      assert.match(JSON.stringify(init?.result), /persistent Node-backed kernel/);
      assert.equal(await server.dispatch({ jsonrpc: "2.0", method: "notifications/initialized" }), null);
      const list = await server.dispatch({ jsonrpc: "2.0", id: 2, method: "tools/list" });
      const { tools } = list?.result as { tools: { name: string }[] };
      assert.deepEqual(tools.map(t => t.name), hostHooks ? [...sky.tools, sky.hostOnly] : sky.tools);
      if (!hostHooks) {
        for (const args of [{}, event("Stop")]) {
          const call = await server.dispatch({ jsonrpc: "2.0", id: 3, method: "tools/call",
            params: { name: sky.hostOnly, arguments: args, _meta: meta } });
          assert.deepEqual(call?.result, { isError: true, content: [text("Unknown tool: turn_ended")] });
        }
      }
    });
  }
});

interface Step {
  tool?: string;
  code?: string;
  event?: string;
  during?: string;
  title?: string;
  timeout_ms?: number;
  invalid?: number;
  image?: boolean;
  text?: string;
  repeatA?: number;
  error?: string;
}

for (const sequence of ["sequenceA", "sequenceB"] as const) {
  test(`v1 ${sequence} replays synthetic requests against a fresh Sky kernel`, async () => {
    await withHost(true, async (server, modules) => {
      if (sequence === "sequenceB") {
        await mkdir(join(modules, "fixture"), { recursive: true });
        await writeFile(join(modules, "fixture/index.js"), "module.exports = 93;");
      }
      let id = 0;
      const call = (name: string, args: object) => server.dispatch({
        jsonrpc: "2.0", id: ++id, method: "tools/call", params: { name, arguments: args, _meta: meta },
      });
      for (const step of sky[sequence] as Step[]) {
        const { code, title, timeout_ms, tool = "js" } = step;
        const args = tool === "js" ? { code, title, timeout_ms }
          : tool === "js_add_node_module_dir" ? { path: modules }
          : step.event ? event(step.event) : {};
        const pending = call(tool, args);
        if (step.during) {
          await delay(150);
          if (step.during === "cancel") {
            assert.equal(await server.dispatch({ jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: id } }), null);
          } else {
            const hook = call(sky.hostOnly, event(step.during));
            await pending;
            assert.deepEqual((await hook)?.result, { isError: false, content: [text("{}")] });
          }
        }
        const reply = await pending;
        if (step.invalid) {
          assert.equal(reply?.error?.code, step.invalid);
          continue;
        }
        const value = step.repeatA ? "A".repeat(step.repeatA) : step.error ?? step.text;
        const content = step.image ? [sky.image] : value === undefined ? [] : [text(value)];
        assert.deepEqual(reply?.result, { isError: step.error !== undefined, content }, code ?? tool);
      }
    });
  }, 15000);
}
