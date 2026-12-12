# OpenCode Browse for external Chromium

The Apple Silicon archive includes the Sky service, browser-use skill and
`browser/browser-client.mjs`. The external browser needs an existing
[OpenCode Browse](https://github.com/anomalyco/browse/tree/v0.4.0) installation
and a paired Chromium extension. The supported interface is
`browse mcp --tools plain` over standard input and output. Sky starts a client
for each scheduled operation and leaves the shared relay and pairing intact.
The Darwin archive ships no Chrome native host, native-messaging manifest,
ChatGPT extension or Node runtime. An existing MCP host can use the installed
client directly. JS callers supply their usual trusted native pipe.

## Select one profile

1. Run `browse --version` and `browse pair --list` as the account running Sky.
   Use the id and display name on the first line for the intended profile.
   Keep the private profile key and pairing material out of config and logs.
   If necessary, follow [Browse setup](https://opencode.ai/product/browse)
   in the intended profile. Sky never installs an extension or pairs for you.
2. Merge these keys into the existing machine file, normally
   `~/.config/sky-cua/sky-cua.toml`. Replace the examples. Use a short absolute
   socket path inside a private directory owned by the account. The same
   `SKY_CUA_CONFIG_PATH` must reach the launcher and the service when overridden.

```toml
[browser_control]
mode = "browse"
browse_binary = "/Users/example/.local/bin/browse"
browse_id = "work"
browse_name = "Work Chromium"
codex_socket_path = "/Users/example/.config/sky-cua/browser.sock"
```

3. Restart the Sky service and MCP client after changing the selection. Check
   `sky-cua-client doctor` and `status(component="browser")` for
   `opencode_browse`, the id, profile, versions and effective commands. Check
   `list_resources(surface="browser", resource="tabs")` before opening a tab.
   Use `browser_open`, `observe(surface="browser", tab_id=...)`, then
   `browser_input(operation="click", tab_id=..., ref=..., appshot_id=...)`.
   Read the result from a new observation. Use `capture_screen(surface="browser", tab_id=...)`
   for a separate image.
4. For JS, expose `SKY_CUA_CODEX_BROWSER_SOCKET_PATH` with that exact Sky socket
   through the host's trusted bridge. Start the Sky service first. The in-app
   browser (`iab`) stays a separate, host-provided, session-scoped endpoint.

```js
await setupBrowserRuntime({ globals: globalThis })
const info = (await agent.browsers.list()).find(b => b.id === "browse:work")
if (info?.transport !== "opencode_browse" || info.metadata.profile !== "Work Chromium")
  throw new Error("Check the selected Browse profile")
const browser = await agent.browsers.get(info.id)
const tab = await browser.tabs.new()
try {
  await tab.goto("http://127.0.0.1:8080/counter")
  const nodes = await tab.dom_cua.get_visible_dom()
  const button = nodes.find(n => n.role === "button" && n.text === "Increment")
  await tab.dom_cua.click({ node_id: button.node_id })
  console.log(await tab.playwright.domSnapshot())
  await display(await tab.screenshot())
} finally {
  await tab.close()
}
```

## Boundaries and recovery

- A missing executable needs an absolute `browse_binary` or a corrected
  service PATH. Browse 0.4.x must offer `status` and `tabs` in plain mode.
  On protocol mismatch, update the CLI and extension together. For an
  offline, ambiguous or renamed selection, open the paired Chromium profile,
  compare both fields with Browse, correct the selection and restart Sky.
  Sky refuses to guess from the default, browser family or current window.
- A user can lend a tab through Browse's toolbar button. Inspect
  `browser.user.openTabs()`, claim only a requested tab with
  `browser.user.claimTab(id)`, then call `tab.close()` to return it.
  Sky checks identity, ownership, read-only and busy/handoff state before
  input. Browse enforces site permissions and allowed origins. Release or
  revocation ends access. `browser.tabs.finalize({keep: []})` closes the
  caller's remaining agent tabs and returns its lent tabs. Other dispositions
  are unavailable. The public MCP catalog has no close operation.
- Use `(await tab.capabilities.get("browserAuth")).request({message})` for
  Browse's human handoff when advertised. The user completes the step and
  chooses Continue within 12 seconds. A timeout does not imply consent.
  After handoff, restart or navigation, re-list and observe again. Re-run
  setup after a broken Sky socket. Recovery requires the same caller and exact
  live targets. Sky drops confirmed closures and refuses changed targets. A stale
  AppShot refusal includes a fresh observation when available. After a lost
  mutation reply, verify page state independently and never replay the action.
- If Browse confirms a new tab but Sky cannot register it, Sky checks the
  original relay, profile, tab and target again before closing it. When
  cleanup is uncertain, check the reported tab id in the paired profile.
  Sky never repeats the open or close operation.
- The [capability matrix](../../packages/browser-use/fixtures/browse.json)
  classifies all 72 JS commands, public MCP branches and corresponding
  service operations. Each entry lists the upstream tools it needs. Direct
  commands use the named operation. Composed commands add Sky-side selection,
  observation or projection. Discovery intersects these entries with the live
  tool list. Check `info.commands`, `info.mcp` and `await browser.documentation()`.
  The MCP catalog omits eval, ranking and mouse movement in Browse mode.
  Status gives the currently usable subset of the remaining operations.
- Browse returns a compact snapshot that can omit matching elements. Sky
  reports partial semantic coverage and disables strict locators and counts.
  Input uses fresh refs or CSS viewport points. Only MCP supports viewport scroll deltas.
  Browse cannot honor JS scroll coordinates. Snapshots expose semantics for referenced nodes,
  without inferred bounds. Files, dialogs, downloads, logs, clipboard,
  arbitrary evaluation, CDP and browser-specific commands outside the
  matrix are unavailable. No action falls back to another browser.

## Upgrade and rollback

Save the previous package and browser-control settings. Install the new
archive normally, merge the keys above, restart and verify the profile before
using a tab. Existing Linux installations keep their selected legacy, hybrid
or strict mode until explicitly migrated. For rollback, close or return
task tabs, restore the previous package and selection, remove the Browse
socket override if added, and restart both Sky processes. Leave Browse and
its pairing in place. Darwin's earlier desktop-only build has no external
browser. If the previous installer leaves a broken browser-use skill link,
remove only the symlink pointing into the replaced Sky package. Check
desktop health after rollback.

## Disposable acceptance

Build the upstream v0.4.0 extension with its frozen lockfile and set
`MACOS_QA_BROWSE_EXTENSION` to its unpacked dist directory and
`MACOS_QA_CHROMIUM_APP` to Chrome for Testing. Run
`just verify-macos-smokes browse` on macOS with Node and the standalone
arm64 Browse binary on PATH. If `browse` is an npm launcher, point
`MACOS_QA_BROWSE_BINARY` at the native executable for guest staging.
`MACOS_QA_BROWSE_ARCHIVE` can select an existing archive for a rerun.
Set `MACOS_QA_PREVIOUS_ARCHIVE` to a trusted desktop-only release to test
upgrade and rollback as part of the same run. The Sky Box runner uses a
guest-only profile and local fixture. Keep the guest's screenshot, pairing
and process logs outside Git.

The macOS 26.6.2 arm64 run used Chrome for Testing 159.0.8154.6 and Browse
CLI, relay and unpacked extension 0.4.0. The installed client discovered the
selected profile. Two JS callers created background tabs concurrently and
one could not close the other's tab. One ref click produced one server
increment and a PNG showing **Counter 1**. The foreground page stayed
visible. After both restarts, the same caller recovered the original
target and an old ref failed. The guest pressed the extension toolbar
action to lend a user tab and continue a pending handoff. Release left
the page visible and the relay reported no tabs. The earlier desktop-only
archive passed health checks before upgrade and after rollback, with the
same Browse profile still paired.
