# OpenCode Browse for external Chromium

Linux x64 and Apple Silicon archives include the Sky service, browser-use
skill and `browser/browser-client.mjs`. External Chromium needs an existing
[OpenCode Browse](https://github.com/anomalyco/browse/tree/v0.4.0) installation
and a paired Chromium extension. Sky uses
`browse mcp --tools all` over standard input and output. Sky starts a client
for each scheduled operation and leaves the shared relay and pairing intact.
Both archives include a native `cua_node` runtime. An existing MCP host
can use the installed client directly. JS callers supply their usual
trusted native pipe.

## Select one profile

On Linux, use the [explicit override](#explicit-override) with an existing
pairing. Set `browse_binary` to the absolute CLI path if it isn't on the
service PATH. The Brave setup steps below apply to macOS.

1. Check `browse --version` and pair the extension in Brave's `Default`
   profile using [Browse setup](https://opencode.ai/product/browse).
   Run Sky and Browse under the same account. Sky never installs an
   extension or pairs for you.
2. Merge these keys into your machine file, normally
   `~/.config/sky-cua/sky-cua.toml`. Replace the synthetic paths. Use a short
   socket path inside a private directory you own. A custom
   `SKY_CUA_CONFIG_PATH` must reach setup, the launcher and the service.

```toml
[browser_control]
mode = "browse"
browse_binary = "/Users/example/.local/bin/browse"
codex_socket_path = "/Users/example/.config/sky-cua/browser.sock"
```

3. Run **`sky-cua-service setup-browse`** once. Sky launches Brave with
   `--profile-directory=Default` and opens a single-use loopback page.
   On macOS, Sky uses the default browser's installed channel when it is
   Brave (including Beta or Nightly). Otherwise it looks for Brave Stable.
   Confirm the profile directory in `brave://version` in the same window,
   return to the setup page and click OpenCode Browse in the toolbar to
   lend only that tab. Never copy the URL to another profile. Close the
   setup tab when finished, including after cancellation or a 90-second
   timeout. No personal tab needs to be lent.
4. Restart Sky and the MCP client. Sky now automatically selects that
   pairing across restarts, regardless of which profile connects first.
   Check `sky-cua-client doctor` and `status(component="browser")` for
   `opencode_browse`, the id, profile, versions and effective commands.
   Check `list_resources(surface="browser", resource="tabs")` before opening a tab.
   Use `browser_open`, `observe(surface="browser", tab_id=...)`, then
   `browser_input(operation="click", tab_id=..., ref=..., appshot_id=...)`.
   Read the result from a new observation. Use `capture_screen(surface="browser", tab_id=...)`
   for a separate image.
5. For JS, expose `SKY_CUA_CODEX_BROWSER_SOCKET_PATH` with that exact Sky socket
   through the host's trusted bridge. Start the Sky service first. The in-app
   browser (`iab`) stays a separate, host-provided, session-scoped endpoint.
   Replace the synthetic id below with the one verified in Sky status.

```js
await setupBrowserRuntime({ globals: globalThis })
const info = (await agent.browsers.list()).find(b => b.id === "browse:example-personal")
if (info?.transport !== "opencode_browse")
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

### Explicit override

To select another profile instead, set **both** fields in the existing
`[browser_control]` table and restart. Use the id shown in that profile's
Browse options and its exact display name from Browse status. Never infer
an id from the name, version or position in the list.

```toml
browse_id = "example-team"
browse_name = "Example Chromium"
```

The override works without setup and takes precedence even when that
profile is offline. Remove both fields and restart to resume Brave Default.
An incomplete override fails closed.

### What Sky remembers

Browse 0.4.x exposes no profile directory in status. Setup matches a
newly lent target on the same relay to one paired extension. Sky checks
`browse pair --list` locally on every connection. It keeps only the
public id and a fingerprint of that id, name and profile UUID beside
the machine file in `sky-cua.toml.browse-Brave-Default.json`. An explicit
selection gets a separate `sky-cua.toml.browse-override-<id>.json` before its first
mutation. Discovery never opens a setup tab or writes a binding. Keep
these files private. Never share pairing output or copy it into config.

## Live JS locators

Check `info.commands` and `await browser.documentation()` for the connected
profile. The JS client exposes `count()`, `click()` and `dblclick()` independently
of compact snapshots. For example, on a page with two forms:

```js
const save = tab.playwright.locator("#billing").getByRole("button", {
  name: "Save",
  exact: true,
})
await save.click()
console.log(await tab.playwright.getByText("Saved", { exact: true }).count())
```

Use CSS in `locator()` and `frameLocator()`. Chain descendant queries with
`locator()`, `getByRole()`, `getByText()`, `getByLabel()`, `getByPlaceholder()`
or `getByTestId()`. Use literal strings. Text and role names use Browse's
case-insensitive substring matching by default. Pass `exact: true` for an
exact match. Test ids always match exactly. Each frame selector must resolve
to one frame. Browse does not support RegExp matcher arguments, locator
filters, positional locator methods, embedded `>>` chains or control characters.

The matrix's `locator.count` requires Browse's script tool with a tab, code
and timeout. Sky supplies a fixed call to `page.locator(...).count()`, with
the validated selector JSON-encoded as a string. Only the matching tab's
numeric result is accepted. A zero is a valid result. No caller can submit a
program. The `click.selector` requirement checks Browse's selector-capable
click tool. Each action sends the same selector directly to Browse for strict
resolution, including when a previous count was one. Zero or multiple matches
refuse input. Click options include button, modifiers, force and `timeoutMs`
from 0 to 10000. Use a fresh observation to verify the result.

## Boundaries and recovery

- A missing executable needs an absolute `browse_binary` or a corrected
  service PATH. Browse 0.4.x must offer `status` and `tabs` over stdio.
  On protocol mismatch, update the CLI and extension together. For an
  offline or ambiguous selection, open the intended profile and check its
  Browse options and pairing. Reconnect the original profile before retrying.
  Sky never substitutes a connected neighbor. Connect each newly paired
  profile once so Sky can check its id and name. Browse can resolve an id as
  a display name after disconnection. If another profile's name matches the
  selected id (ignoring case), give the other profile a distinct Browse
  name and check the pairing again. If you deliberately renamed
  or replaced the pairing, stop Sky, verify the new identity and move only
  the affected binding aside. Repeat setup for Default or update the explicit
  fields, restart and verify status before acting. Reopen tabs after changing
  identity. Setup never overwrites an existing binding.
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
  After handoff, restart or navigation, re-list and observe again. Call
  `setupBrowserRuntime()` again after a broken Sky socket. Recovery requires
  the same caller and exact live targets. Sky drops confirmed closures and
  refuses changed targets. A stale AppShot refusal includes a fresh observation
  when available. After a lost mutation reply, verify page state independently
  and never replay the action.
- If Browse confirms a new tab but Sky cannot register it, Sky checks the
  original relay, profile, tab and target again before closing it. When
  cleanup is uncertain, check the reported tab id in the paired profile.
  Sky never repeats the open or close operation.
- The [capability matrix](../../packages/browser-use/fixtures/browse.json)
  classifies all 72 JS commands, public MCP branches and corresponding
  service operations. Each entry lists the tools or locator capabilities it needs. Direct
  commands use the named operation. Composed commands add Sky-side selection,
  observation or projection. Discovery intersects these entries with the live
  tool list. Check `info.commands`, `info.mcp` and `await browser.documentation()`.
  The MCP catalog omits eval, ranking and mouse movement in Browse mode.
  Status gives the currently usable subset of the remaining operations.
- Browse returns a compact snapshot that can omit matching elements. Sky
  reports partial semantic coverage. Never infer a live count from it.
  MCP input uses fresh refs or CSS viewport points. Only MCP supports viewport scroll deltas.
  Browse cannot honor JS scroll coordinates. Snapshots expose semantics for referenced nodes,
  without inferred bounds. Files, dialogs, downloads, logs, clipboard,
  arbitrary evaluation, CDP and browser-specific commands outside the
  matrix are unavailable. No action falls back to another browser.

## Upgrade and rollback

Save the previous package and browser-control settings. Close or return
existing task tabs first. Older tab handles lack the pairing fingerprint
and cannot be recovered by this release. Install the new
archive normally, merge the keys above, restart and verify the profile before
using a tab. See [migration and recovery](../operations/browser-control-plane-migration.md). For rollback, close or return
task tabs, restore the previous package and selection, remove the Browse
socket override if added, and restart both Sky processes. Leave Browse and
its pairing in place. Darwin's earlier desktop-only build has no external
browser. If the previous installer leaves a broken browser-use skill link,
remove only the symlink pointing into the replaced Sky package. Check
desktop health after rollback.

## Disposable acceptance

Prepare the [Darwin runtime](../operations/cua-node-dependency-bumps.md)
and keep `SKY_CUA_CUA_NODE_CACHE_ROOT` set. Build the upstream v0.4.0
extension with its frozen lockfile and set
`MACOS_QA_BROWSE_EXTENSION` to its unpacked dist directory and
`MACOS_QA_CHROMIUM_APP` to Chrome for Testing. Run
`just verify-macos-smokes browse` on macOS with Node and the standalone
arm64 Browse binary on PATH. If `browse` is an npm launcher, point
`MACOS_QA_BROWSE_BINARY` at the native executable for guest staging.
`MACOS_QA_BROWSE_ARCHIVE` can select an existing archive for a rerun.
Set `MACOS_QA_PREVIOUS_ARCHIVE` to a trusted desktop-only release to test
upgrade and rollback as part of the same run. Sky Box uses two disposable Chrome for
Testing profiles with the same Browse name. A guest launcher routes Brave's
exact Default switch into the test browser. JS and MCP clicks must change
only the chosen profile's counter in both startup orders and after an
override. Set `MACOS_QA_BRAVE_APP` to a local Brave Browser app bundle for
a separate directory check in the same guest. That check uses one disposable
data root, focuses the other profile, then opens a page in Default and
reads back its profile-local marker. Only Chrome for Testing runs Browse.
Keep the guest's screenshot, pairing and process logs outside Git.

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

### Ref input and caller recovery

The connected acceptance run for #64 used the same macOS, Chrome and Browse
versions above. The guest derived the extension onboarding origin from its
manifest key. Sky's wire `getInfo` and structured browser status agreed with
Browse on the paired browser id, profile name, extension version and relay.
They identified provider `browse` and transport `opencode_browse`. After
[#104](https://github.com/becksclair/sky-cua/pull/104), there is no native
host or primary extension connection to select. The saved pairing stays
selected across connection order changes. The
[migration guide](../operations/browser-control-plane-migration.md)
explains why legacy mode now fails validation.

An installed MCP ref click incremented the counter once and focused Decoy.
Browse's `type(ref, text)` then moved focus to Message before one input
event. A fresh observation and the page's independent HTTP receipt agreed
on the active field, its value `Q` and the unchanged decoy. Replaying
either consumed ref failed. The Rust fixture in `just verify-rust` checks
the preceding snapshot, tab, resolved ref and exact tool arguments.

Three protocol clients ran against the installed service and real relay.
One used the Codex pipe and two used service IPC with OpenCode and Pi
caller metadata. The fixtures spoke the protocols directly.
Concurrent tab lists returned only each owner's tab. Each cross-owner
navigation failed and the server saw just the three original page loads.
The same tabs and Chrome targets survived new connections and a deliberate
Sky restart. Only the restart changed daemon generation. Pipe `ping` returned
`pong` before and after each pass. Sky handles this heartbeat locally.
There is no periodic extension heartbeat over the per-operation stdio
connection. The tab reads exercise Browse separately.

To repeat the protocol checks with a synthetic relay, run
`cargo build --locked -p sky-cua-service -p sky-cua-client` followed by
`uv run pytest -q scripts/test_browser_control_acceptance.py`. The suite
covers omitted mode and explicit `browse`. For the separate IAB locator
check, omit `--output-root` from `scripts/assemble_cua_node.py` so Playwright
lands under `out/components/cua-node-<target>`. Set the Chrome path explicitly
to fail the test if either dependency is missing.

```sh
SKY_CUA_TEST_CHROME="/path/to/Chrome executable" \
  bun test packages/browser-use/test/runtime.test.ts \
  -t 'generated locator programs execute against a real Chrome DOM'
```

With bundled Playwright and fresh headless Chrome, the generated programs
matched one filtered button and filled the labeled input. This exercised
a real DOM with a fixture IAB connection. No host IAB session was used.
