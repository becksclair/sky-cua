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
different trigger under full cover on macOS 26.6.2 (Build 25G83), starting
with `Cover` frontmost above a same-process sibling above the target window
and the physical pointer parked at `(10, 10)`. Each trial compared the app's
own callbacks or DOM event stream with 20 ms window-order, focus, pointer and
button samples through 1.5 s of settlement. None of these routes satisfies the
background invariants, so all three remain foreground in ordinary mode and
refuse before dispatch with `SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` in strict
background-only mode.

| Route to the covered window | Independent effect | Why it stays off |
| --- | --- | --- |
| AppKit hover: clean `MouseMoved` (pressure 0, click count 0, subtype 0, delta X = 1) bare, after balanced or open activation notices, primed, raw `CGEvent`, or zero-delta `ScrollWheel` | `NSWindow.sendEvent` received the moves and forwarded them only to `firstResponder`. Neither `TrackView` nor an `inVisibleRect` tracking area on `firstResponder` ran `mouseEntered` or tracking-area `mouseMoved`. | No hover |
| AppKit hover: `NSEvent.enterExitEvent(.mouseEntered)` then clean `MouseMoved` sweep | With open activation and the window's own private per-launch `trackingNumber` (captured only from an earlier foreground physical hover), one `mouseEntered` arrived with order, focus and pointer unchanged. The same number bare (inactive), `0`, `1`, and `trackingNumber + 1` under open activation all produced zero `mouseEntered` callbacks. | `trackingNumber` is per-launch and unavailable via KVC or cross-process WindowServer/AX APIs. |
| Brave 159.1.101.63 and Electron 45.4.1 hover: clean `MouseMoved` (bare, balanced, open, primed, raw `CGEvent`), `MouseEntered` with `0`, zero-delta `ScrollWheel`, and an open-activation `MouseMoved` sweep after a covered left-click | Zero DOM `mousemove`, `pointermove` or `:hover` events reached Blink across all hover trials at calibrated pixel-exact coordinates. The covered left-click and a covered `balanced` right-click positive control at `(60, 40)` both reached the page without raising the window, yet the subsequent `MouseMoved` sweep still produced zero hover events. | No hover |
| AppKit context menu: bare, balanced, balanced down-only, open-activation, primed (held or deactivated), `Control`+left-click, or `AXShowMenu` on both `NSMenu.popUpContextMenu` and `NSView.menu` | Every route that opened a native menu raised the target window above `Cover` (and above its sibling). Sending synthetic deactivation after priming closed the menu (`menuDidClose`) while leaving the target raised. Non-raising routes (`Control`+left balanced, down-only on `NSView.menu`, `AXShowMenu` on a custom `rightMouseDown` view) opened no menu. | Order changed |
| AppKit drag on `NSDraggingSession` (`beginDraggingSession`): balanced, open-activation, or primed (subtype `0` or `3`) | Balanced and open notices delivered all 14 events to `NSWindow.sendEvent` with zero view callbacks. Primed notices raised the target above `Cover`, started `NSDraggingSession`, fired `draggingEntered` and four `draggingUpdated` callbacks at `x = 45..60`, and then `CoreDrag` cancelled (`operation = 0`) ~456 ms before `LeftMouseUp` arrived because physical `NSEvent.pressedMouseButtons` stayed `0`. | Raises and cancels (`CoreDrag` requires physical drag state) |
| AppKit drag on a plain custom `NSView` (`mouseDown`/`mouseDragged`/`mouseUp`) or `NSSlider`: balanced, open-activation, or primed | Under genuine full cover (`Cover` frontmost), balanced and open notices gave zero callbacks on the plain `NSView` (and were inconsistent even when the app was active); primed notices completed the drop but raised the target above `Cover`. `NSSlider` moved to 100 in 6/6 balanced and 6/6 open trials without raising, while primed raised the target. | Plain views drop or raise; `NSSlider` already has strict `AXValue` (`SetValue`), and external callers cannot distinguish view drag implementations. |

The AppKit results confirm hard OS, AppKit and CoreDrag limits on macOS
26.6.2. A window ignores `NSTrackingArea` moves until an enter event carries
both open activation and the private region number WindowServer assigned at
launch; `NSWindow.sendEvent` otherwise routes `MouseMoved` only to
`firstResponder`. Brave and Electron similarly delivered zero DOM `mousemove`,
`pointermove` or `:hover` events under cover even immediately after a covered
click reached the renderer. Every route that opened a native `NSMenu` popup
ordered the owner window above the cover, and synthetic deactivation closed it.
`CoreDrag` sessions read physical button state from WindowServer and cancel before
`LeftMouseUp`, while custom `NSView` drags either receive no callbacks when
inactive or raise the owner when primed. Because Sky cannot tell from outside
whether a native AppKit view is a slider, a custom drag handler or an
`NSDraggingSession`, covered native drags stay physical (and sliders keep
their verified `AXValue` route).

The installed `gestures` suite locks these limits with live negative controls
alongside the ordinary foreground fallbacks: in strict `background_only: true`
mode, covered AppKit `move`, `secondary_click` and `drag`, as well as covered
Brave and Electron `move`, all refuse before dispatch with
`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`, zero callbacks, stationary pointer and
unchanged window order.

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
