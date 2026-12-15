# Covered macOS pointer gestures

On macOS 26.6.2, only the page menu and the in-document drag in Brave and
Electron preserved the physical pointer, foreground app and window order
under full cover. All three applications needed a physical move for hover.
These are the [#136](https://github.com/becksclair/sky-cua/issues/136)
results on one 1440 × 900 display at 1×.

| Surface and action | Independent effect in front and after delivery under cover | Route when covered |
| --- | --- | --- |
| AppKit hover | One tracking entry at x = 120 turned the indicator yellow. | Activated, raised and moved the pointer |
| AppKit secondary click | One right press at x = 60 opened a real context menu. It stayed open until explicit dismissal. | Activated, raised and moved the pointer |
| AppKit drag | One drag session moved the token from x = 30 to 210. The same view accepted one drop and the source finished with `.move`. | Activated, raised and moved the pointer |
| Brave and Electron hover | Trusted motion entered the hover region at x = 120. The page title and accessible indicator changed. | Activated, raised and moved the pointer |
| Brave and Electron secondary click | One page context menu opened at x = 60. “Inspect token” appeared and could be dismissed. | Background |
| Brave and Electron drag | The token moved 180 points. The page recorded the release at x = 210 and the token bounds matched. | Background |

Coordinates are local to the fixture track. Each foreground reference used
the physical pointer. The covered tests start with another application
above a sibling window of the same process, above the target. For a
foreground fallback the service reports `ProcessTargetedInputUnavailable`
and verifies the recipient before posting. The physical pointer can also
trigger a hover under its old position during activation. The comparison
starts outside both tracking regions to isolate a requested hover.

## Why the native path stays physical

In separate experiments, posting a move to an inactive window failed to
trigger hover. Six AppKit variants varied activation notices and event
subtype. A window-addressed secondary click opened the native menu but
raised its owner over the cover. The same posting method for a drag
produced no AppKit drag callbacks. None of those probes established a
pointer-preserving native route. The service chooses the physical route
before dispatch and never repeats a posted gesture through another route.

## Other covered routes

[#145](https://github.com/becksclair/sky-cua/issues/145) looked for a
different trigger under full cover on the same macOS version. Each trial
compared the app's own callbacks with the cover's samples. None of these
routes is enabled.

| Route to the covered window | Independent effect | Why it stays off |
| --- | --- | --- |
| AppKit hover: a posted move, bare or after activation notices, a priming click, a drag type or a scroll event | `sendEvent` received the move. No tracking callback ran. | No hover |
| AppKit hover: a window enter event, then a move | With the window's own tracking number, one `mouseEntered` and its moves arrived. Order and pointer stayed unchanged. With zero in a fresh window, neither an entry nor the moves arrived. An adjacent number, tried after a successful entry, added no second entry. | The number changed on each launch. Only the target process saw it, in an earlier physical hover. |
| Brave and Electron hover: the same moves and a window enter event with number zero | The page title showed no new entry during these trials, before or after a physical hover. A posted secondary click in the same trial did reach it. In an earlier Electron trial one move arrived after that click had already set the hover state. The last click also logged an entry and a move before its press, and the trace cannot show which input caused them. | No hover confirmed |
| AppKit context menu: posted secondary click or `AXShowMenu` | Every route that opened the menu also raised a window of the app over the cover. `AXShowMenu` raised the sibling. | Order changed |
| AppKit drag on a plain view or slider: window-addressed drag after balanced activation notices | Most trials delivered one press, its moves and one release with order unchanged. One plain-view trial lost all of them, and an earlier slider trial had no effect. | Inconsistent |
| AppKit drag session: the same events | The session started and then ended as cancelled, with no drop. | No drop |

The AppKit result fits its tracking code. A window ignores moves until an
enter event carries the private region number that the window server gave
it. Without the balanced notices, the same drag raised the target over the
cover. Sky cannot tell from outside whether a view runs its own drag loop
or starts a drag session, so a covered native drag stays physical.

Background delivery requires an inactive Chromium engine, window-local
event support and both endpoints inside one measured document. The suite
checks refusal of a drag onto browser chrome before mouse-down. Electron
can report zero DOM `buttons` on intermediate moves. Controls that poll
physical buttons, tab tear-off, system drags across applications and other
displays remain unverified. A completed post still needs a fresh observation.

## Pacing and interruption

Both drag routes ignore `duration_ms`. They hold for 80 ms at either end
and interpolate one step per 16 points, rounded up and limited to 8–40
steps, pausing 8 ms after each. A physical click or drag first moves to the
start and waits 40 ms. A secondary click holds for 30 ms. Scheduling and
target checks add time.

A floating panel over the destination exposed a second risk. The old
service reported a completed drag even though the fixture recorded a
cancellation. Checking just the next step allowed a partial drag. Sky now
checks the planned points before moving and again after hover. While the
button is held, the window server reports the exact owner and visible
frame without waiting for the app's drag loop. An ordinary window may
move or resize within the distance already dragged, rounded to the next
whole point. The fixture checks a 60-point title-bar move and a 60-point
resize separately from a window shifting itself on mouse-down.

With the installed 0.12.12 service, moving or closing the native source on
mouse-down let the drag continue to its old destination. The service now
stops on the first failed check, posts a release at the last point and
returns `CuaActionOutcomeUnknown`. Both fault cases left zero buttons down.
An MCP cancellation after the press also released early in the native
fixture and in covered Electron. The separate `cua-cancellation` suite
covers loss of the client and of the reply reader.

## Reproduce

Follow the [Sky Box prerequisites](2026-12-macos-desktop-probes.md#reproduce-in-a-disposable-guest).
Use a Darwin arm64 standalone archive and application bundles only. Tests
create disposable browser profiles. The run used Brave 159.1.101.63 and
Electron 45.4.1. The installed service executable runs directly with the
guest runner's existing grants. The suite checks its socket peer, executable
hash and effective permissions. Launch Services permission recovery is
covered separately.

```sh
export MACOS_QA_ARCHIVE="/path/to/sky-cua-darwin-arm64.tar.gz"
export MACOS_QA_CHROMIUM_APP="/Applications/Brave Browser.app"
export MACOS_QA_ELECTRON_ZIP="/path/to/electron-v45.4.1-darwin-arm64.zip"
just verify-macos-smokes gestures
just verify-macos-smokes cua-cancellation
just verify-macos-smokes engines
~/.agents/skills/sky-box/scripts/sky-box release --lease "$LEASE_ID"
```

Set `LEASE_ID` from the receipt. The [installed suite](../../scripts/macos_qa/installed_gestures.py)
uses `sky.move` from the installed REPL and `desktop_pointer` over MCP.
The [AppKit fixture](../../scripts/macos_qa/Gestures.swift) records native
callbacks, window IDs and state. The [page](../../scripts/macos_qa/gestures.js)
uses trusted events, counters and window titles. Fully covered renderers
can defer AX updates, so the runner exposes a strip only after checking
the covered results and then reads the menu and token bounds.

The [cover](../../scripts/macos_qa/Fixture.swift) samples the physical
pointer, pressed buttons, frontmost PID, stack and system-wide hit at both
drag endpoints through settlement. Short changes between samples remain
possible. The [engine suite](../../scripts/macos_qa/gestures.py) also checks
backend cancellation, movement and closure in Electron.

The held-event sequence and release rules draw on
[Cua's mouse driver](https://github.com/trycua/cua/blob/d44f3550701f4dc04322dcee43ba3e53089396fc/libs/cua-driver/rust/crates/platform-macos/src/input/mouse.rs)
and [Peekaboo's pointer lifecycle](https://github.com/openclaw/Peekaboo/blob/61fe1417660c98f9dcb3eb3e93bb9089a50ccc87/Core/PeekabooAutomationKit/Sources/PeekabooAutomationKit/Services/UI/ExactWindowHeldPointerLifecycle.swift).
[Cua's hover notes](https://github.com/trycua/cua/blob/d44f3550701f4dc04322dcee43ba3e53089396fc/libs/cua-driver/rust/crates/platform-macos/src/input/hover.rs)
also distinguish posted moves from tracking callbacks. These probes use
ordinary daemon input without renderer injection or remote debugging.
