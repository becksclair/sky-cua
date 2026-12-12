# `@heliasar/browser-use`

Browser components for the sky-cua release. Sky handles external Chromium through OpenCode Browse. Bun
builds the package and Node 26 runs the resulting `browser-client.mjs`. The
client installs `agent` and `display` through:

```js
const { setupBrowserRuntime } = await import("@heliasar/browser-use");
await setupBrowserRuntime({ globals: globalThis });
```

The explicit `SKY_CUA_CODEX_BROWSER_SOCKET_PATH` selects a Sky service.
[OpenCode Browse](../../docs/features/opencode-browse.md) reports
`opencode_browse` with a pinned profile and effective command list. Select the
exact `browse:<id>` after checking its profile. The [matrix](fixtures/browse.json)
records every direct, composed and unavailable command. In Codex Desktop, the
client also discovers task-scoped pipes under `/tmp/codex-browser-use`, probes
them through trusted `nodeRepl.nativePipe.createConnection`, and accepts a
`host_provided_iab` only when its native type and Codex session identity match
the current trusted request metadata. It does not launch a browser, daemon, MCP
server, or proxy.

`await agent.browsers.list()` reports the concrete `transport` for every
accepted backend. `await agent.browsers.get("iab")` can resolve only
`host_provided_iab`. A Browse entry cannot satisfy an IAB request.

The `extension` API category describes the external browser in the public JS
contract. Check its effective command list before use. Only the independent
IAB path can route native CDP commands. `bun run build` produces the canonical
client, which the installed package and the daemon socket tests consume.

## Native Linux enhancement layer

`bun run build` also emits `build/sky-enhancements.mjs`, separately from the
external `browser-client.mjs`. Standalone installation keeps this artifact at
`~/.local/share/sky-cua/browser/sky-enhancements.mjs` and installs the Codex
`sky-browser-enhancements` skill separately. Native Browser keeps its original
client, service, instructions and version. Activate the helper explicitly on
each tab that needs it; ordinary native setup remains unchanged.

```js
const { setupBrowserRuntime } = await import("<native plugin>/scripts/browser-client.mjs");
const agent = await setupBrowserRuntime();
const browser = await agent.browsers.get("iab");
nodeRepl.write(await browser.documentation());
const tab = await browser.tabs.new();
const { decorateSkyTab } = await import("<fixed install root>/browser/sky-enhancements.mjs");
decorateSkyTab(tab);
await tab.goto("http://localhost:3000/");
nodeRepl.write(await agent.documentation.get("capabilities/tab/cdp"));
await tab.sky.expectNavigation(
  () => tab.goto("http://localhost:3000/next"),
  { timeoutMs: 5000, url: "http://localhost:3000/next" },
);
```

This additive helper requires a fresh top-level navigation after its pre-action
event cursor and successful callback completion, then optional URL and load
readiness. One deadline covers the whole wait. It does not change native
`tab.playwright.expectNavigation`, cancel an expired callback, retry actions,
or bypass native capability/origin restrictions. Navigate a fresh tab to its
intended HTTP(S) page before CDP use. Lost/truncated history rejects the wait;
same-origin navigation is the verified scope.

Native clipboard, dialogs, downloads, assets, auth, screenshot and AX behavior
remain upstream. This layer does not add ranking.
See the [evidence-backed inventory](../../docs/research/2026-11-native-browser-enhancement-baseline.md).
