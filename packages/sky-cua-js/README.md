# `@heliasar/sky-cua`

Private pure-ESM model-facing Computer Use compatibility facade for the
already-running sky-cua service. The package is bundled into `cua_node` and is
never published.

The only runtime export at the package root is the lazy named export `sky`.
Linux exposes `activate_window`, `appshot_capture`, `click`, `drag`,
`get_screenshot`, `move`, `press_key`, `scroll`, and `type_text`.
On macOS the facade works on individual windows. Narrow the typed client with
`"list_apps" in sky` before using its Darwin methods.

## macOS

Start the installed service through its host first. In a REPL turn with
`session_id` and `turn_id` metadata, inspect the windows with
`const { sky } = await import("@heliasar/sky-cua")` and
`nodeRepl.write(await sky.list_apps())`. Keep the exact PID and decimal window
ID together. Pass a listed window directly or use its two identity fields.
For example, given the chosen `pid` and `window_id`:

```js
const target = { pid, window_id };
const shot = await sky.get_app_state({ request_id: "before", target });
nodeRepl.write([shot.image, shot.appshot.semantic_projection.elements]);
// After inspecting the image, supply x and y in that image's pixels.
const outcome = await sky.click({ observation: shot.observation, x, y });
nodeRepl.write(outcome);
const after = await sky.get_app_state({ request_id: "after", target });
nodeRepl.write(after.appshot.semantic_projection.elements);
```

| Method | Darwin behavior and limits |
| --- | --- |
| `list_apps()` | Visible windows grouped by PID. Titles can repeat. |
| `get_app_state`, `appshot_capture` | Same window AppShot. Pass `request_id` and exactly one of `target` or `frontmost: true`. Screen Recording is required. Set `flags.include_ax_text` to false for pixels alone. Check `ax_status` and coverage before relying on text. |
| `activate_window` | Requires an observation. Requests foreground activation and verifies the exact window. |
| `click`, `perform_secondary_action` | Image `x`, `y`. Click supports left or right and one to three clicks. Secondary action is a single right click. |
| `move`, `drag` | Move uses `x`, `y`. Drag uses `from_x`, `from_y`, `to_x`, `to_y` within the image. Hover can move the physical pointer. |
| `scroll` | Image `x`, `y` and a cardinal `direction`. No pixel-distance option. |
| `press_key`, `type_text` | One `key` chord or literal `text`. No held keys. Command and Control shortcuts may need foreground focus. |
| `set_value` | Exact `element_index` from this image's semantic projection and a string `value`. Requires a writable Accessibility element. Never substitutes typing. |
| `press` | Pass the observed `element_index` of an enabled control offering `click`. Invokes AXPress once. |
| `perform_action` | Pass `element_index` and an `action` of `show_menu` (advertised as `showmenu`), `pick`, `increment` or `decrement`. A menu request invokes AXShowMenu directly. Use `perform_secondary_action` for a right mouse click at a point. |
| `select_text` | Pass `element_index`, zero-based `offset` and `length` in UTF-16 code units, as in JS string offsets. Zero length sets a caret. Both ends must fall on composed character boundaries. |

On macOS, `appshot.observation` says whether pixels and text were checked as
one state. `confidence: "unverified"` is normal, and `causes` says what was
missing. `reuse: "read_only"` means the AppShot supports no input. `effect_unconfirmed`
means that it may still show the window before an earlier action. Without a
preview this happens only if that action never returned success, and it lasts
until the app exits. Do not observe repeatedly to wait for it to clear. No status
authorizes input. Every action checks the live window again.

Read `appshot.semantic_projection.elements` from the same observation. Indices
can change after any action. Choose a unique control by its observed context
and check `semantic_actions`. For example, on a focused editor offering
`select_text` with value `A😀é`, use
`await sky.select_text({observation, element_index, offset: 1, length: 2})`
to select the emoji. Selection requires a complete, unprotected editable value
of at most 4,096 UTF-16 units and a single current selection. The service
checks focus, text and range, sets only the selection, and verifies the range
and unchanged value. The reply contains no selected text.

`press`, `perform_action`, and `select_text` each require their own
`mac.<method>` capability (`mac.press`, `mac.perform_action`,
`mac.select_text`). They refuse `background_only: true` in the backend before
input after capability negotiation. In ordinary mode the app can raise
itself or open a menu. Activate explicitly and reobserve if the editor needs
focus. Acknowledgement of an action does not establish its effect. A press
or `show_menu` can time out while a native dialog or menu remains open. After
`SKY_CUA_ACTION_OUTCOME_UNKNOWN`, inspect the app before deciding what to
do. Never retry automatically or substitute a point click.

Supply the latest `observation` with each action. Coordinates are local to the
returned image, including a scaled or shifted crop. Keep them unchanged.
Accessibility is required for target validation and event posting for physical
input. Inspect the returned diagnostics for foreground fallback and read the
window again to confirm the effect. A successful dispatch alone proves no
change in the target. Reobserve after a dialog change, `SnapshotStale`, a new
capture or a service restart. An old service can return
`SKY_CUA_CAPABILITY_MISSING` before input.

### Verify an expected transition

For a known foreground change, supply an `effect` on `press` or
`perform_action`. Both require `mac.effect.v1` on the dispatch connection.
The desktop MCP equivalent is `desktop_action` with `operation: "press"`,
the exact `pid`, `window_id`, `appshot_id`, `snapshot_id`, `element_index`
and `effect`. Observe with that PID and window ID on the same connection first.

```js
const result = await sky.press({
  observation, element_index,
  effect: { kind: "window_title", expected: "Document 2" }
});
if (result.effect?.outcome !== "verified") throw new Error("Stop and observe again");
```

Use `window_title` for the whole title, `value` with an observed
`element_index` for static text or numeric controls, or `selected` with an
observed `element_index` and boolean `expected`. Strings are exact and limited
to 1–256 UTF-8 bytes. The target must still have its observed state before
the write. Preexisting matches, dialogs and unsupported modes refuse.
Notifications trigger targeted reads. A changed value other than the
expectation, lost focus, cancellation or expiry after possible input stops
verification. Treat an unknown outcome as a possible write and never replay
it. A receipt revision identifies a local read and cannot authorize input.

Checked actions omit the implicit 100 ms delay. An explicit configuration
value still delays the reply after verification. Linux, older clients and
Mac actions without a predicate keep their existing pacing. A legacy press
only acknowledges dispatch. If no safe predicate exists or the capability
is unavailable, stop and obtain a fresh observation before deciding what
to do next.

### Background-only actions

Set `background_only: true` alongside `observation` on a Darwin action.
Omission and `false` keep ordinary delivery. Dispatched strict actions require
`mac.background_only.v1` on the dispatch connection (rechecked after
reconnect); `drag_between` refuses locally with
`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` before transport. The target application
must be inactive.

Use `set_value` on a writable, numeric Accessibility slider.
Supply an in-range numeric string. Sky checks ownership and reads back the
value without posting events, moving the pointer, activating or focusing.
An unchanged value needs no write. Verify the effect in the app separately.
A control can report the requested AX value while its visible value stays
unchanged.

Use `scroll` with `direction: "up"` or `"down"` at pixels inside one unambiguous
AppKit scroll pane. The pane needs a writable vertical bar and one measurable
document. Sky checks movement of both and sends nothing at a confirmed edge.

Use `press_key` in the existing focused, unprotected AppKit text area of
the inactive app's key window. For background-only shortcuts and typing,
the editor must expose a list containing exactly one selection that matches
its current range. A unique enabled standard menu binding
permits `Cmd+A`, `Cmd+Down` from a caret or `Cmd+Up`. These set and verify
the selection directly. `Ctrl+A` posts a process key pair only from a
first-line caret with no matching menu binding. Both installed callers
matched the foreground selection for each chord in the AppKit fixture.

In the same writable text area, use `type_text` for short plain text or
`press_key` for one unmodified lowercase ASCII letter whose direct key
matches the current layout. Both installed clients verified the text and
selection in the AppKit fixture. The editor must expose up to 4,096 UTF-16
units of text. A request can insert up to 12 segments of 20 units each,
without splitting surrogate pairs. Omit control characters, line separators
and function keys. Sky checks the recipient and insertion between pairs.
Interruption or redirection can leave a prefix. Observe again before
continuing and never replay a request whose outcome is unknown.

Both ordinary and background-only keyboard input require a reliable check for
protected content. On WebKit and Safari, an ordinary foreground text control
that returns `kAXErrorNoValue` for `AXContainsProtectedContent` is permitted
only when `AXUIElementCopyAttributeNames` reads cleanly, includes `AXRole`,
omits `AXContainsProtectedContent`, and `AXSubrole` is not `AXSecureTextField`.
Password inputs (`AXSecureTextField`), protected AppKit editors, and
unverifiable fields remain refused. Do not retry a refusal with a different
input method.

In Brave and Electron, use vertical `scroll` in one fully visible named
region with a single column of aligned text rows. Leave more than 1.5
points on every side between the region and the page or any enclosing
container. Aim near the start of the text, inside the horizontal span
shared by all rows. Sky reveals a
clipped row through Accessibility and checks that the row became visible,
the sampled rows moved in the requested direction and the region stayed
put. At a confirmed edge it sends nothing. Both installed clients passed
up and down in both fixtures.
Page scrolling, partly clipped regions, activation, indexed actions (`press`,
`perform_action`, `select_text`), and pointer gestures (`click`,
`perform_secondary_action`, `drag`, `drag_between`, `move`) across AppKit,
Brave, Electron, and WebKit windows are refused before input with
`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` and a reason. Permission and stale
observation errors still apply. Never retry a refusal without the policy.

An application can react to a value change, including raising a window.
Sky samples order for two seconds and reports a detected raise as
`WindowOrderChanged` on this or a later action or capture. Sampling can
miss brief or later changes. Sky never restores focus. A failed readback
after a possible write is an unknown outcome. Reobserve before continuing.

Pass `{ signal }` as a second argument to cancel a capture or action. The next
request waits for the daemon to finish cleanup. Cancelling an entire REPL
cell closes the kernel connection and interrupts its active turn. Darwin
deadlines include time in the client queue. After a write, cancellation, a
timeout or a lost reply can mean `SKY_CUA_ACTION_OUTCOME_UNKNOWN`. Check the
actual target before deciding what to do next. The facade never resends that
action. Linux-only full-screen `get_screenshot` is absent on macOS.

## Configuration and other targets

The `@heliasar/sky-cua/phone` subpath exports the lazy `phone` facade,
`createPhoneClient`, bound `PhoneDeviceSession` objects, the complete v1 Phone
operation surface, and screenshot byte/data-URL/image-emission helpers. It uses
the same service socket and per-call `nodeRepl.requestMeta` provenance as the
Computer facade. A bound session becomes terminal after disconnect and never
silently reconnects or retries an ambiguous mutation.

Configuration is read only on first enumeration or use. `OAI_SKY_CONFIG_PATH`
takes precedence over `SKY_CUA_JS_CONFIG_PATH`; both accept the upstream-shaped
JSON object with `target`, `post_action_sleep_ms`, `mouse_size_px`, and the
first-party optional `service_socket_path`.

The facade connects directly to the owner-only sky-cua service socket. It never
launches, restarts, or invokes the daemon or its MCP server. Mutating calls
require `session_id` and `turn_id` in `nodeRepl.requestMeta`, use a separate
CancelTurn connection for cancellation, and never retry a mutation after an
ambiguous disconnect. The optional `requestMeta.deadline_ms` is the service
contract's integer `1..30000` action deadline; no deadline alias is supported.
Linux screenshots retain the upstream array shape but use the service's WebP bytes and
do not call `nodeRepl.emitImage` implicitly.

The future `@heliasar/sky-cua/advanced` subpath is intentionally documented but
not implemented in v1.

## Screenshot performance benchmark

Run the Linux benchmark against an already-running service:

```sh
bun run benchmark:screenshot -- --socket /run/user/1000/sky-cua/service.sock --iterations 100
```

The socket path may also be the first positional argument and iterations the
second. Iterations default to `100`; the socket follows the facade's normal
environment/runtime/cache fallback. The benchmark never starts, stops, or
restarts the service and adds no authentication or sandbox layer.

The benchmark holds one raw NDJSON connection and one public-facade connection,
sends exactly one health request per connection, warms each once, then
interleaves measured `get_screenshot` reads. It reports raw and facade p50/p95
latency and fails above 10% facade p95 overhead. Every measured pair must have
the same screenshot count, but raw and facade captures are validated
independently because they observe the desktop at different times. Each lane
must produce existing absolute `.webp` paths, valid WebP dimensions, and
internally consistent bytes and data URLs. Aggregate facade binary payload size
may exceed the aggregate raw payload by at most 5%; the compatibility `data_url`
character count is reported separately because it is an explained
representation, not another wire payload.

The package command supplies `--expose-gc`. Post-GC heap samples fail only when
growth exceeds both the bounded allowance and per-iteration slope while at
least 70% of samples continue rising. Screenshots are reads: requests contain
no `post_action_sleep_ms`, while the facade retains its default 100ms pacing for
mutating actions without an effect predicate.

For a fast calculation, parity, and connection-semantics check that does not
contact the real service, including exact path, bytes, dimensions, and data-URL
adapter transformation parity against deterministic fake-daemon captures:

```sh
bun run benchmark:screenshot:self-test
```
