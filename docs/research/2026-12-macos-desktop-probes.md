# macOS desktop probes and obscured-window clicks

On 2026-12-12 all ten [live probes](https://github.com/becksclair/sky-cua/issues/63)
passed. A floating cover exposed a wrong-window click even after successful
activation. The backend now checks the hit window before posting physical
input. For [Brave and Electron](https://github.com/becksclair/sky-cua/issues/73),
both coordinate clicks and element presses reached the intended control
once with the cover and sibling still above the target.

## Reproduce in a disposable guest

Run from the checkout on Apple Silicon with Sky Box, Xcode Command Line
Tools, cargo-nextest and a uv-managed Python 3.12. Supply a local Chromium
browser bundle and a Darwin arm64 Electron distribution archive. The run
used Brave 159.1.101.63 and Electron 45.4.1 on macOS 26.6.2 with one
1440 × 900 display at 1×. The guest already had all three grants.

```sh
just verify-macos-smokes preflight
MACOS_QA_CHROMIUM_APP="/Applications/Brave Browser.app" \
MACOS_QA_ELECTRON_ZIP="/path/to/electron-v45.4.1-darwin-arm64.zip" \
just verify-macos-smokes all
# Set LEASE_ID to the lease_id from this worktree's receipt.
~/.agents/skills/sky-box/scripts/sky-box release --lease "$LEASE_ID"
```

The [adapter](../../.sky-box.toml) stages the [runner](../../scripts/macos_desktop_smoke.py)
and only the test executables, debug binaries and fixtures that the suite uses.
One guest session can run several suites, such as
`just verify-macos-smokes "compact-context ax-revisions"`. Each then gets its own
evidence folder, and `suites.json` holds the results.
`probes` and `native` work without either app distribution. Use `chromium`,
`electron` or `engines` to run a subset with the corresponding binaries.
Each app gets a new profile and a local page. The client and daemon use a
private home, XDG directories and socket. No extension or debugging port is
involved. Keep the receipt's evidence directory private. It contains
`results.json`, probe logs, images, daemon traces, MCP payloads and
independently sampled window state.

## Ten ignored tests

Each probe ran in a separate nextest process. The runner requires the
named test to pass and checks the fixture output.

| Test | Observed result |
| --- | --- |
| `live_status_reads_without_prompting` | Accessibility, Screen Recording and Post Event all granted |
| `live_enumerate_displays` | Primary display resolved to a CoreGraphics display ID at 1× |
| `live_enumerate_windows` | Target and Sibling appeared with distinct IDs under one PID |
| `live_front_process_tracks_without_run_loop` | Cover → Target matched GetFrontProcess, lsappinfo, AX and the window list. NSWorkspace in the same process still reported Cover. |
| `live_ax_dump_window_candidates` | Both standard windows were present, with Target marked main |
| `live_ax_read_trees` | Exact window match twice, six elements each time, no truncation or timeout |
| `live_ax_walk_pid` | Eight nodes read, six emitted and 22 round trips on each walk |
| `live_ax_batch_cost` | Full, core and role-only reads completed over eight elements, plus action names |
| `live_capture_window_and_display` | Three 510 × 362 Target captures and three 1440 × 900 display captures with verified coordinate mapping |
| `live_missing_window_is_geometry_missing` | Window 4294967294 returned `CaptureSourceGeometryMissing` |

## Activation and a slow responder

A secondary click forces the foreground path. A separate AppKit process
covered a counter button and recorded every mouse-down. Before the fix a
floating cover received the click and incremented its own counter while
the daemon reported success. After the fix the checks observed the following.

| Initial state | Front app after request | System-wide hit after request | Counter and pointer |
| --- | --- | --- | --- |
| Normal cover in front | Target | Target | Target 0 → 1, foreground fallback reported |
| Floating cover in front | Target | Cover | Refused, no counter or pointer change |
| Target active under the floating cover | Target | Cover | Refused, no counter or pointer change |

The cover received zero mouse-downs and the sibling stayed unchanged.
Both refusals returned `ActionRequiresPhysicalInput`. Activation itself
can change focus before the refusal. The hit test samples the drag origin
or action point and cannot prevent a later change between check and post.

One fixture stalled its Accessibility label getter for five seconds.
Daemon traces showed the slow and healthy window reads on their respective
`sky-cua-ax-<pid>` threads. A second client on the same socket completed
health in 13 ms while the slow request was outstanding. The observation
returned one element with `AccessibilityCoverageLimited`, a deadline
diagnostic and `semantics_complete=false` after 1.28 s. A subsequent
observation of Target returned its counter by 1.39 s, before the getter
answered. [Desktop requests serialize](../features/service-desktop-request-lane.md).
The concurrent request was health.

## Desktop MCP in Brave and Electron

The first walk found no web area in either process. Both exposed one
after the application role read and activation requests. Brave went from
58 to 65 nodes despite accepting neither write. Electron went from 12 to
19 and accepted `AXManualAccessibility`. The first observation exposed
the `Increment fixture` button at (160, 317) in Brave and (180, 232) in
Electron, each 225 × 63 desktop points. Both advertised `click` on a fresh
observation 2.4 s later. The runner never retries an input.

In the final run, both engines went from zero to four web descendants
in the returned tree. A [unit test](../../crates/sky-cua-macos/src/ax/chromium.rs)
exercises a separate case where both walks hit the same cap and the
second returns more web content. The live pages fit within the budget.

The cover left a strip visible during startup. [Windows covered since
creation](#windows-covered-since-creation) behave differently. An
already-active tree blocks the wake check. For every click the cover
enclosed the entire target and the system-wide hit at the control belonged to the cover.

| Control | State read back independently | Element press | Coordinate click |
| --- | --- | --- | --- |
| Brave canvas | Mouse-down, mouse-up and click at (168, 18) | No press action | Background |
| Brave page button | Page click count | Background | Background |
| Brave toolbar Back | Page history change count | Background | Background |
| Electron canvas | Mouse-down, mouse-up and click at (168, 18) | No press action | Background |
| Electron page button | Page click count | Background | Background |
| Electron native Close | Intercepted close count, window stayed open | Background | Background |

Each `desktop_pointer` call used a fresh window `observe` and its AppShot
and snapshot IDs. Coordinates came from measured element bounds and the
verified image dimensions. A separate process read back the window title
with the new counter, the sibling and cover state, frontmost PID, ordered
window IDs, hit PID and physical pointer. Each count advanced by one.
The sibling, cover contents, foreground app and physical pointer stayed
unchanged. All six coordinate clicks reported `ProcessTargetedInput`.
No foreground fallback occurred.

**Background** means stacking and the covering hit also stayed unchanged.
The cover stayed in front of the same-process sibling and the sibling
stayed in front of the target. Both overlapped the canvas and page button
at the requested point. Each app's first click landed three quarters of
the way across the canvas and one quarter down. The page reported a
single trusted, unmodified left click with the expected event sequence.

Before the fix, bare window-addressed clicks raised the target on both
page buttons and on Brave Back. The covering app still had focus.
Posting a window-specific AppKit activation notice, clicking,
then posting deactivation kept the order but lost the first content click.
Posting **both notices before the click** preserved order and delivered
the click. The backend never reorders a cover to hide a raise.

The runner rejects foreground fallback, a `WindowOrderChanged` diagnostic
or an independently observed raise. In addition to before and after
snapshots, a timer in the cover samples its active state, the window
order and the real pointer through delivery and the settling period.
The runner requires a sample during the call and another after the
settling period begins. Four runs of ten clicks yielded 792, 867, 799 and
789 samples. Every sample showed the original order, an active cover and
an unchanged pointer. The timer requested a 10 ms interval. The longest
observed gap within a trace was 54 ms. Changes between samples or later
are possible. The experiment covers an inactive process on one display.

## Windows covered since creation

`just verify-macos-smokes cold` takes the same engine inputs as `engines` and
checks [#135](https://github.com/becksclair/sky-cua/issues/135). An opaque
[cover](../../scripts/macos_qa/ColdCover.swift) fills the display at the
floating level before each browser starts with a new profile. It samples the
window server throughout. The [runner](../../scripts/macos_qa/cold.py) fails
if a browser window ever appears above or outside the cover, or if samples
are more than 250 ms apart. The [page](../../scripts/macos_qa/cold.html)
reports its load and visibility through its title, without Accessibility.

Each engine gets one observation as soon as both pages have loaded and
another 2.4 s later. Only the second can lead to a press, and only once.

| Engine | Initial walk | Activation | Reread | Second observation | Input |
| --- | --- | --- | --- | --- | --- |
| Brave, 2 of 4 runs | 57 elements, no web area | Neither write accepted | 57 elements, no web area | Unchanged | None |
| Brave, 2 of 4 runs | 57 elements, no web area | Neither write accepted | 61 elements, page button without a press | Unchanged | None |
| Electron, 4 of 4 runs | 11 elements, no web area | `AXManualAccessibility` accepted | 15 elements, page button without a press | Press available | One press, count 0 → 1 |

No walk was truncated or timed out. The first observation took
268 to 540 ms and the second 78 to 315 ms. The longest gap between cover
samples was 101 ms.

Brave's page reported itself hidden 1.2 to 1.4 s after its first window
appeared. Its result varied between runs, which suggests a race between
activation and that change. Electron's page never reported itself hidden, so
its result does not cover a renderer that knows it is hidden.

Before the fix, both Brave results claimed `semantics_complete: true` with no
diagnostic. They now report `AccessibilityWebContentMissing` or
`AccessibilityWebActionsMissing` and leave the toolbar usable. Nothing
uncovers the window or repeats an action. Electron's press left the sibling,
cover, pointer, focus and window order unchanged for 2.5 s after it returned.

A `cold_<engine>: PASS` means the report was truthful. Read the `_wake` and
`_press` results to learn whether the page woke and was pressed.

## Covered AppKit controls and menus

`just verify-macos-smokes menu` checks the raise reported in
[#130](https://github.com/becksclair/sky-cua/issues/130) on macOS 26.6.2, one
1440 × 900 display at 1×. One process owns a target and two more windows, all
enclosed by a second application's window. The fixture logs its own callbacks
and a separate process samples the stack every 20 ms. Times are from one run,
relative to the MCP response.

| Control | Used by the app itself | Element press | Coordinate click |
| --- | --- | --- | --- |
| Button | Order kept | Order kept | Raised before the response |
| Button that opens a menu 0.8 s later | Raised | Raised 756 ms after the response | Raised before the response |
| Pop-up button | Raised | Raised 70 ms after the response | Foreground path |
| Custom view without AX actions | Not tested | No element | Raised before the response |
| Text view | Not tested | Not tested | Raised before the response, caret placed |

Every control acted once and no other control acted. Except on the foreground
path, the cover kept focus and the physical pointer stayed put.

Five more cases sent a second call. Three sent it before the menu opened.
After a refused call and after a press on another button, the raise was
reported once and each button acted once. After `activate_window`, no raise
was reported, because the caller had asked for one. After the menu closed,
both MCP and the macOS JS protocol reported the earlier raise exactly once
on activation. Before the fix, the JS protocol left it for the next window
capture to report. In one run the menu opened
while the second press was in flight. The button acted once, the application
answered too late and the press returned `CuaActionOutcomeUnknown`.

- **The menu raises its window.** AppKit did this with no Sky CUA input. The
  menu is a separate window at layer 101. The document itself also moves above
  the cover and stays there after the menu closes. The element press returned
  first, and the previous build never reported that raise.
- **The requested click raises its window.** The priming click did not. The
  order changed only after the second mouse-down.
- **The priming click had a second effect.** With a custom view under the
  activation point, each click on another control also clicked that view.
  Accessibility returned no action there, so the old check accepted the point.
  Posting the priming click 40 points outside the window made the window key
  and reached no view. The window's frame did not change. The fixture keeps a
  hit counter in a sibling window under that outside point. It logged no click.
  With the window in the display's top-left corner the outside point is off
  the display, and the requested click still acted once.
- **The closing deactivation dismissed a menu.** A pop-up opened by a
  background click closed about 200 ms later, when the "deactivated" event
  arrived. A sibling over the pop-up hid its role from the app-wide hit
  test. With that sibling present the menu closed after 218 ms on the old
  route. The foreground path kept it open for 1,872 ms, until the fixture
  closed it.

Throwaway probes compared other event orders. Posting both notices before the
click, as for Chromium, kept the order and worked on buttons, pop-ups and the
custom view, but the text view ignored the click. No order tried placed the
caret without raising the window. The backend cannot tell from Accessibility
which views ignore such a click, so it keeps the sequence that works for all of
them and reports the raise.

TextEdit, Calculator and a SwiftUI button, toggle, picker and menu were also
clicked once each through the daemon. Each acted once. The picker and menu
took the foreground path.

## Background scroll

`just verify-macos-smokes scroll` checks [background scrolling](https://github.com/becksclair/sky-cua/issues/77)
in the same guest, with the same Brave and Electron builds. A separate process
reads each region's position from the window title: the first visible line of
an AppKit text view, or a scroll offset. A cover window encloses the target or
leaves a strip of it visible, and a sibling window of the target's process
overlaps it. Every `desktop_scroll` call named a snapshot element and asked for
three pages, which is 90 points.

A wheel event posted to the target process had no effect. It carried the same
window fields and window-local location as a working background click. The
window never received it, and its title stayed `doc=1`.

The backend now scrolls a window that is not focused through Accessibility and
reads the result back. AppKit scroll areas expose a settable scroll bar
`AXValue`. Chromium and Electron expose neither scroll bars nor scroll actions.
They report content scrolled out of a region as 1 pt slivers clamped to its
edge, and `AXScrollToVisible` on such a sliver scrolls only that region. A
visible row measured before and after confirms the move.

| Region | Before → after | Result |
| --- | --- | --- |
| Native document, at the top, up | doc 1 → 1 | Boundary, nothing sent |
| Native inner area, at the top, up | inner 1 → 1, outer 0 → 0 | Boundary, nothing sent |
| Native document, down | doc 1 → 6 | Background |
| Native inner area, down | inner 1 → 6, outer 0 → 0 | Background |
| Native outer area, down | outer 0 → 77 pt, inner 6 → 6 | Background |
| Web page or inner region, at the top, up | page 0, inner 0 | Boundary, nothing sent |
| Web inner region, down | inner 0 → 111, page 0 → 0 | Background |
| Web inner region, target fully covered | inner 111 → 231 | Background |
| Web page, down | page 0 → 220 (Brave), 227 (Electron) | Background |
| Web inner region cut off by the page | inner 231 → 591, page unchanged | Reported foreground fallback |

Each background and boundary call left the frontmost application, the window
order, the physical pointer and the cover unchanged. The sibling was also
unchanged and neither window received a wheel event. The cover sampled order,
activity and pointer throughout each call, as for clicks. The daemon's own
readback matched the titles: 111 points for the web region, and 220 (Brave)
and 227 (Electron) for the page. The native outer area reported about 90 points
and moved 77. Its distance is estimated from the extent of its content.

The web fixture keeps the inner rows inside a wrapper and has a sticky bar. A
wrapper clamped to the region hides the rows past its edge, so an earlier build
took the region for page content and scrolled the page instead. The region now
looks through wrappers clamped to its edge. Movement is judged on several rows,
since the sticky bar stays put while the page scrolls.

A fully covered Electron page updated its title only after a strip was
uncovered. The Accessibility readback had already measured the move, and the
runner never repeats a scroll.

An earlier build revealed content of a region that the page had scrolled
partly out of view. Chromium clamps such a region's frame to the page, so the
region looked visible. The page scrolled as well, and the backend reported an
unknown outcome rather than success. A region touching the page's edge now
counts as cut off and is refused before anything is sent.

A refused route falls back to the foreground path, which activates the window.
`BackgroundScrollUnavailable` comes first among the diagnostics and gives the
reason. A write that moved nothing, or that moved the enclosing region, returns
`CuaActionOutcomeUnknown` and is never retried on another route. A focused
window keeps the physical wheel.

Geometry alone leaves two cases open. A region whose top the page has cut off
and that is already at its bottom looks like an ordinary section of the page,
so scrolling down moves the page, as a physical wheel would through scroll
chaining, and the result names the page. A row that is only partly visible at
the edge looks like a row flush against it, so a region less than one row from
its end reports the boundary.
