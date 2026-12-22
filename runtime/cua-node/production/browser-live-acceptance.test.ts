import { strict as assert } from "node:assert";
import { createHash } from "node:crypto";
import { EventEmitter } from "node:events";
import {
  chmodSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "bun:test";
import {
  browserInfoMatchesAcceptance,
  buildAcceptanceCode,
  buildMcpRequests,
  closeNodeRepl,
  combinePrimaryAndCleanupErrors,
  parseBrowserAcceptanceArgs,
  parseToolResult,
  selectBrowserInfoForAcceptance,
  validateInstalledSelection,
  validateShutdownResponse,
  type BrowserAcceptanceOptions,
} from "./browser-live-acceptance.ts";
import { solidPng } from "./solid-png.ts";

function iabBrowserEvidence(sessionId: string): Record<string, unknown> {
  return {
    id: "iab",
    name: "Codex In-app Browser",
    type: "iab",
    transport: "host_provided_iab",
    metadata: {
      codexSessionId: sessionId,
      skyCuaBridgeTransport: "host_provided_iab",
    },
  };
}

class FakeNodeRepl extends EventEmitter {
  exitCode: number | null = null;
  signalCode: NodeJS.Signals | null = null;
  pid = 4242;
  alive = true;
  stdinClosed = false;
  signals: NodeJS.Signals[] = [];
  readonly stdin = {
    end: (): void => {
      this.stdinClosed = true;
      if (this.exitOnStdin) queueMicrotask(() => this.exit(0, null));
    },
  };

  constructor(
    private readonly exitOnSignal: NodeJS.Signals | null,
    private readonly exitOnStdin = false,
  ) {
    super();
  }

  kill(signal: NodeJS.Signals): boolean {
    this.signals.push(signal);
    if (signal === this.exitOnSignal) queueMicrotask(() => this.exit(null, signal));
    return true;
  }

  private exit(code: number | null, signal: NodeJS.Signals | null): void {
    this.exitCode = code;
    this.signalCode = signal;
    this.alive = false;
    this.emit("exit", code, signal);
  }
}

function imageItem(bytes: Buffer, mimeType = "image/png"): Record<string, unknown> {
  return {
    type: "image",
    data: bytes.toString("base64"),
    mimeType,
    _meta: { "codex/imageDetail": "original" },
  };
}

function completeEvidence(options: BrowserAcceptanceOptions, before: Buffer, after: Buffer) {
  return {
    browser: iabBrowserEvidence(options.sessionId),
    navigation: { requested_url: options.url, final_url: options.url },
    keyboard: {
      method: "PlaywrightLocator.type+press",
      key: "End",
      text: options.typedText,
      value: options.typedText,
    },
    click: { actual: true, button_name: options.buttonName },
    readback: options.typedText,
    screenshot: {
      method: "Tab.screenshot",
      emitted: true,
      expected_width: 2,
      expected_height: 2,
      before_byte_length: before.length,
      after_byte_length: after.length,
    },
    request_meta: {
      session_id: options.sessionId,
      turn_id: options.turnId,
      "x-codex-turn-metadata": {
        session_id: options.sessionId,
        turn_id: options.turnId,
      },
    },
  };
}

function toolResponse(images: Array<Record<string, unknown>>, evidence: unknown) {
  return {
    jsonrpc: "2.0",
    id: 2,
    result: {
      content: [...images, { type: "text", text: JSON.stringify(evidence) }],
      isError: false,
      _meta: {
        "codex/toolSurface": {
          kind: "browserUse",
          backend: "iab",
          browserId: "iab",
        },
      },
    },
  };
}

/** The response a run that emitted these two screenshots would return. */
function screenshotResponse(
  options: BrowserAcceptanceOptions,
  before: Buffer,
  after: Buffer,
  mimeType = "image/png",
) {
  return toolResponse(
    [imageItem(before, mimeType), imageItem(after, mimeType)],
    completeEvidence(options, before, after),
  );
}

function solidWebp(marker: number): Buffer {
  return Buffer.from(
    marker === 0
      ? "UklGRjwAAABXRUJQVlA4IDAAAADQAQCdASoDAAMAAgA0JaACdLoB+AADsAD+8MQL/yC5YXXI1/8gP+QH/ID/+PIAAAA="
      : "UklGRjgAAABXRUJQVlA4ICwAAACQAQCdASoDAAMAAgA0JaACdLoAA5gA/vmTb/+QH/+QH/+QH/8gP+IXeyAwAA==",
    "base64",
  );
}

function fixture(): { options: BrowserAcceptanceOptions } {
  const root = mkdtempSync(join(realpathSync(tmpdir()), "browser-live-acceptance-"));
  mkdirSync(join(root, "bin"), { recursive: true });
  mkdirSync(join(root, "plugins/browser-use/scripts"), { recursive: true });
  const nodeRepl = join(root, "bin/node_repl");
  const browserClient = join(root, "plugins/browser-use/scripts/browser-client.mjs");
  writeFileSync(nodeRepl, "#!/bin/sh\nexit 0\n", "utf8");
  chmodSync(nodeRepl, 0o755);
  writeFileSync(
    browserClient,
    "export async function setupBrowserRuntime() {}\n",
    "utf8",
  );
  const digest = (path: string): string =>
    createHash("sha256").update(readFileSync(path)).digest("hex");
  const nodeReplHash = digest(nodeRepl);
  writeFileSync(
    join(root, "manifest.json"),
    JSON.stringify({
      runtime_name: "cua_node",
      node_repl_path: "bin/node_repl",
      node_repl_sha256: nodeReplHash,
      components: {
        browser_use: {
          entrypoint: "plugins/browser-use/scripts/browser-client.mjs",
        },
      },
    }),
    "utf8",
  );
  return {
    options: parseBrowserAcceptanceArgs(
      [
        `--runtime-root=${root}`,
        `--browser-client=${browserClient}`,
        "--scenario=iab",
        "--url=https://example.test/acceptance",
        "--session-id=session-1",
        "--turn-id=turn-1",
      ],
      {},
    ),
  };
}

test("requires the IAB scenario and rejects Skynet selection", () => {
  const common = [
    "--url=https://example.test/acceptance",
    "--session-id=session-1",
    "--turn-id=turn-1",
  ];
  assert.equal(
    parseBrowserAcceptanceArgs(["--scenario=iab", ...common], {}).scenario,
    "iab",
  );
  assert.throws(() => parseBrowserAcceptanceArgs(["--scenario=unknown", ...common], {}), /must be iab/u);
  assert.throws(
    () =>
      parseBrowserAcceptanceArgs(["--scenario=iab", ...common], {
        CODEX_BROWSER_PROVIDER: "SkYneT",
      }),
    /forbidden/u,
  );
});

test("acceptance selects only truthful session-matched native transports", () => {
  const iab = iabBrowserEvidence("session-1");
  const relabelledExtension = {
    id: "iab:compatibility-extension",
    name: "Chrome",
    type: "iab",
    transport: "opencode_browse",
    metadata: {
      codexSessionId: "session-1",
      skyCuaBridgeType: "extension",
      skyCuaBridgeTransport: "opencode_browse",
    },
  };
  const extension = {
    id: "browse:fixture",
    name: "Chrome",
    type: "extension",
    transport: "opencode_browse",
    metadata: { skyCuaBridgeTransport: "opencode_browse" },
  };
  assert.equal(browserInfoMatchesAcceptance(iab, "iab", "session-1"), true);
  assert.equal(
    browserInfoMatchesAcceptance(relabelledExtension, "iab", "session-1"),
    false,
  );
  assert.equal(
    selectBrowserInfoForAcceptance(
      [relabelledExtension, extension, iab],
      "iab",
      "session-1",
    ),
    iab,
  );
});

test("validates the selected installed node_repl and fixed manifest browser entrypoint", () => {
  const { options } = fixture();
  const selection = validateInstalledSelection(options);
  assert.equal(selection.browserClient, options.browserClient);
  const alternateClient = join(options.runtimeRoot, "plugins/browser-use/other.mjs");
  writeFileSync(alternateClient, "export {};\n", "utf8");
  options.browserClient = alternateClient;
  assert.throws(
    () => validateInstalledSelection(options),
    /is not the manifest entrypoint/u,
  );
});

test("rejects Skynet browser-client paths before command construction", () => {
  const { options } = fixture();
  options.browserClient = join(
    options.runtimeRoot,
    "plugins/skynet-browser-use/scripts/browser-client.mjs",
  );
  assert.throws(
    () => validateInstalledSelection(options),
    /must not be a Skynet client path/u,
  );
});

test("rejects a node_repl shutdown error instead of accepting its response", () => {
  assert.throws(
    () =>
      validateShutdownResponse({
        jsonrpc: "2.0",
        id: 4,
        result: null,
        error: { code: -32603, message: "shutdown failed" },
      }),
    /must be result:null with no error/u,
  );
});

test("acknowledged shutdown that ignores SIGTERM escalates to SIGKILL", async () => {
  const child = new FakeNodeRepl("SIGKILL");
  validateShutdownResponse({ jsonrpc: "2.0", id: 4, result: null });
  const exit = await closeNodeRepl(child, 5);
  assert.equal(child.stdinClosed, true);
  assert.deepEqual(child.signals, ["SIGTERM", "SIGKILL"]);
  assert.deepEqual(exit, { code: null, signal: "SIGKILL" });
  assert.equal(child.alive, false);
});

test("fails when SIGKILL escalation cannot confirm node_repl exit", async () => {
  const child = new FakeNodeRepl(null);
  await assert.rejects(
    closeNodeRepl(child, 5),
    /child PID 4242 did not exit after SIGKILL/u,
  );
  assert.deepEqual(child.signals, ["SIGTERM", "SIGKILL"]);
  assert.equal(child.alive, true);
});

test("preserves shutdown protocol failure when forced cleanup also fails", async () => {
  const primary = new Error(
    "node_repl shutdown response must be result:null with no error",
  );
  const child = new FakeNodeRepl(null);
  let cleanupFailure: unknown;
  try {
    await closeNodeRepl(child, 5);
  } catch (error) {
    cleanupFailure = error;
  }
  const combined = combinePrimaryAndCleanupErrors(primary, cleanupFailure);
  assert.equal(combined.cause, primary);
  assert.equal(combined.errors[0], primary);
  assert.match(combined.message, /shutdown response must be result:null/u);
  assert.match(combined.message, /cleanup also failed/u);
  assert.match(combined.message, /did not exit after SIGKILL/u);
});

test("confirms node_repl is no longer live before shutdown succeeds", async () => {
  const child = new FakeNodeRepl(null, true);
  const exit = await closeNodeRepl(child, 5);
  assert.deepEqual(exit, { code: 0, signal: null });
  assert.equal(child.alive, false);
  assert.deepEqual(child.signals, []);
});

test("constructs structured IAB command with metadata, keyboard, click, readback, and tool surface trigger", () => {
  const { options } = fixture();
  const selection = validateInstalledSelection(options);
  const code = buildAcceptanceCode(options, selection);
  assert.match(code, /agent\.browsers\.get\(selectedInfo\.id\)/u);
  assert.match(code, /host_provided_iab/u);
  assert.match(code, /\.type\("CUA NODE BROWSER ACCEPTANCE"/u);
  assert.match(code, /input\.press\("End"/u);
  assert.match(code, /input\.evaluate\(\(element\) => element\.value/u);
  assert.match(code, /getByRole\("button"/u);
  assert.match(code, /await okButton\.click/u);
  assert.match(code, /await acceptanceTab\.screenshot\(\)/u);
  assert.match(code, /await nodeRepl\.emitImage\(beforeScreenshot\)/u);
  assert.match(code, /await nodeRepl\.emitImage\(afterScreenshot\)/u);
  assert.match(code, /finally \{\s+await acceptanceTab\.close\(\)/u);
  assert.match(code, /browser-live-readback/u);
  const requests = buildMcpRequests(options, selection);
  const call = requests[1] as { params: { _meta: Record<string, unknown> } };
  assert.deepEqual(call.params._meta, {
    session_id: "session-1",
    turn_id: "turn-1",
    "x-codex-turn-metadata": { session_id: "session-1", turn_id: "turn-1" },
  });
});

test("parses and verifies complete structured live evidence", () => {
  const { options } = fixture();
  const beforePng = solidPng(16);
  const afterPng = solidPng(240);
  const parsed = parseToolResult(screenshotResponse(options, beforePng, afterPng), options);
  assert.deepEqual(parsed.navigation, {
    requested_url: options.url,
    final_url: options.url,
  });
  assert.deepEqual(parsed.tool_surface, {
    kind: "browserUse",
    backend: "iab",
    browserId: "iab",
  });
  assert.deepEqual(parsed.emitted_images, {
    before: {
      mime_type: "image/png",
      byte_length: beforePng.length,
      width: 2,
      height: 2,
      detail: "original",
    },
    after: {
      mime_type: "image/png",
      byte_length: afterPng.length,
      width: 2,
      height: 2,
      detail: "original",
    },
  });
});

test("accepts WebP-default screenshots at the display scale", () => {
  const { options } = fixture();
  const beforeWebp = solidWebp(0);
  const afterWebp = solidWebp(1);
  const parsed = parseToolResult(
    screenshotResponse(options, beforeWebp, afterWebp, "image/webp"),
    options,
  );
  assert.deepEqual(parsed.emitted_images, {
    before: {
      mime_type: "image/webp",
      byte_length: beforeWebp.length,
      width: 3,
      height: 3,
      detail: "original",
    },
    after: {
      mime_type: "image/webp",
      byte_length: afterWebp.length,
      width: 3,
      height: 3,
      detail: "original",
    },
  });
});

test("rejects missing or malformed screenshot image evidence", () => {
  const { options } = fixture();
  const signatureOnly = Buffer.from("89504e470d0a1a0a", "hex");
  const evidence = completeEvidence(options, signatureOnly, signatureOnly);
  assert.throws(
    () => parseToolResult(toolResponse([], evidence), options),
    /screenshots were not emitted/u,
  );
  const empty = { type: "image", data: "", mimeType: "image/png" };
  assert.throws(
    () => parseToolResult(toolResponse([empty, empty], evidence), options),
    /screenshots were not emitted/u,
  );
  assert.throws(
    () =>
      parseToolResult(
        toolResponse([imageItem(signatureOnly), imageItem(signatureOnly)], {
          ...evidence,
          screenshot: { ...evidence.screenshot, after_byte_length: 7 },
        }),
        options,
      ),
    /byte length does not match/u,
  );
});

test("rejects signature-only PNG and header-only WebP screenshots", () => {
  const { options } = fixture();
  const validPng = solidPng(32);
  assert.throws(
    () =>
      parseToolResult(
        screenshotResponse(options, Buffer.from("89504e470d0a1a0a", "hex"), validPng),
        options,
      ),
    /truncated/u,
  );
  assert.throws(
    () => parseToolResult(screenshotResponse(options, validPng.subarray(0, -4), validPng), options),
    /truncated/u,
  );
  const headerOnly = Buffer.alloc(30);
  headerOnly.write("RIFF", 0, "ascii");
  headerOnly.writeUInt32LE(22, 4);
  headerOnly.write("WEBPVP8X", 8, "ascii");
  headerOnly.writeUInt32LE(10, 16);
  assert.throws(
    () => parseToolResult(screenshotResponse(options, headerOnly, solidWebp(0), "image/webp"), options),
    /no complete WebP image payload/u,
  );
});

test("rejects identical decoded before and after screenshots", () => {
  const { options } = fixture();
  const png = solidPng(64);
  assert.throws(
    () => parseToolResult(screenshotResponse(options, png, png), options),
    /identical decoded pixels/u,
  );
});
