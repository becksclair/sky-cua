# Native macOS input timing and keyboard layouts

## Decision

Reduce the requested hold from 30 to 12 ms for a single window-addressed
Chromium click when the activation and deactivation checks see the same
other app in front. Keep the 30 ms hold for multiple clicks, an active sibling,
uncertain foreground state, primed AppKit clicks and physical clicks. Keep
the existing hover, scroll, drag, text and chord delays. No retry or per-app
history is involved.

Across the four covered Brave and Electron groups, 24/24 clicks at each hold
reached the intended control exactly once. Median dispatch-to-effect time fell
from 92.8 to 61.2 ms and p95 from 131.4 to 73.7 ms. Median measured down-to-up
spacing fell from 84.1 to 53.5 ms. The virtual machine routinely slept longer
than requested. At the 12 ms setting only four of 24 measured holds were
under 20 ms, with a minimum of 12.6 ms. An earlier run added two such holds
in 24 trials. All six succeeded. These numbers cover only the native path
in this guest.

## Guest results

The December 15, 2026 run used the arm64 macOS 26.6.2 guest, Brave 159.1.101.63,
Electron 45.4.1 and the debug service and nextest archive from `b54e4ea4`.
All 87 default trials passed. Seven of the 243 trials failed, all at experimental
settings. There were 3,203 trace records. Four additional desktop service
clicks, one per engine and layout, each produced down, up, click and one count
increment. The cover stayed active, the pointer and window order stayed fixed
and no sibling changed.

Read each cell as **passed/attempted · median spacing · p50/p95 acceptance**,
in milliseconds. A dash means no applicable gap or no successful effect.
The first column of results uses the previous production setting. Only the two
engines' window single-click rows now use the reduced setting by default.
Failed cells append **missing/extra/redirected/held** counts. All other counts
were zero. No callback was duplicated in this run.

| App and layout | Route | Variable (ms) | Prior | Reduced | Zero |
| --- | --- | --- | --- | --- | --- |
| Brave US | HID | Click hold 30 → 12 | 3/3 · 100.1 · 215.7/228.4 | 3/3 · 27.2 · 131.0/144.5 | 3/3 · 0.0 · 113.5/117.9 |
| Brave US | HID | Double-click gap 40 → 15 | 3/3 · 66.1 · 322.3/368.8 | 3/3 · 59.4 · 327.5/339.9 | 3/3 · 0.1 · 227.3/310.6 |
| Brave US | Window | Click hold 30 → 12 | 6/6 · 64.9 · 76.6/111.5 | 6/6 · 55.9 · 64.2/71.4 | 6/6 · 0.0 · 16.2/19.2 |
| Brave US | Window | Double-click gap 40 → 15 | 3/3 · 63.4 · 201.6/214.7 | 3/3 · 18.8 · 140.8/220.1 | 3/3 · 0.1 · 213.1/216.7 |
| Brave French | Window | Click hold 30 → 12 | 6/6 · 100.7 · 109.6/136.1 | 6/6 · 37.6 · 45.9/65.5 | 6/6 · 0.0 · 11.8/21.3 |
| Electron US | HID | Click hold 30 → 12 | 3/3 · 61.2 · 154.3/205.1 | 3/3 · 41.8 · 139.9/173.7 | 3/3 · 0.0 · 99.0/122.8 |
| Electron US | HID | Double-click gap 40 → 15 | 3/3 · 99.8 · 350.3/390.6 | 3/3 · 70.2 · 265.2/323.9 | 3/3 · 0.1 · 228.6/301.8 |
| Electron US | Window | Click hold 30 → 12 | 6/6 · 64.5 · 87.2/131.4 | 6/6 · 54.3 · 61.8/66.6 | 6/6 · 0.0 · 14.1/27.7 |
| Electron US | Window | Double-click gap 40 → 15 | 3/3 · 90.6 · 255.6/311.0 | 3/3 · 71.6 · 267.7/292.5 | 3/3 · 0.1 · 167.8/185.7 |
| Electron French | Window | Click hold 30 → 12 | 6/6 · 69.5 · 81.2/129.1 | 6/6 · 35.8 · 43.2/77.7 | 6/6 · 0.0 · 13.6/15.7 |
| AppKit US | AX | Press | 3/3 · — · 0.8/0.8 | — | — |
| AppKit US | HID | Click hold 30 → 12 | 3/3 · 98.3 · 203.2/237.8 | 3/3 · 58.4 · 161.2/179.2 | 3/3 · 0.0 · 118.6/120.8 |
| AppKit US | HID | Hover dwell 40 → 12 | 3/3 · 88.4 · 201.6/231.9 | 2/3 · 46.6 · 111.7/170.8 · 1/1/0/0 | 0/3 · 0.0 · —/— · 3/3/0/0 |
| AppKit US | HID | Double-click gap 40 → 15 | 3/3 · 116.7 · 423.6/430.4 | 3/3 · 59.9 · 316.6/330.9 | 3/3 · 0.1 · 299.6/313.0 |
| AppKit US | HID | Drag edges 80 → 30 | 3/3 · 154.4 · 576.1/651.4 | 3/3 · 58.8 · 500.1/566.0 | 3/3 · 0.1 · 380.0/412.8 |
| AppKit US | HID | Drag step 8 → 4 | 3/3 · 31.8 · 624.4/678.9 | 3/3 · 20.6 · 479.1/531.3 | 3/3 · 0.0 · 405.3/427.9 |
| AppKit US | HID | Scroll gap 8 → 4 | 3/3 · 28.8 · 179.5/202.1 | 3/3 · 18.1 · 116.0/139.2 | 0/3 · 0.0 · —/— · 6/0/0/0 |
| AppKit US | HID | Text gap 4 → 2 | 3/3 · 18.1 · 29.3/41.5 | 3/3 · 11.6 · 20.9/24.6 | 3/3 · 0.1 · 10.4/11.2 |
| AppKit US | HID | Chord gap 4 → 2 | 3/3 · 20.4 · 34.4/35.8 | 3/3 · 9.1 · 21.8/22.0 | 3/3 · 0.0 · 10.9/12.5 |
| AppKit US | HID | Cancel drag | 3/3 · — · —/— | — | — |
| AppKit US | HID | Cancel chord | 3/3 · — · —/— | — | — |
| AppKit US | Process | Text gap 4 → 2 | 3/3 · 16.9 · 33.9/35.8 | 3/3 · 11.6 · 25.2/25.8 | 3/3 · 0.2 · 15.2/17.9 |
| AppKit US | Process | Chord gap 4 → 2 | 3/3 · 17.2 · 36.3/40.3 | 3/3 · 8.5 · 25.0/27.1 | 3/3 · 0.0 · 10.6/16.8 |
| AppKit US | Window | Click hold 30 → 12 | 3/3 · 92.7 · 539.5/551.2 | 3/3 · 16.0 · 441.6/513.9 | 3/3 · 0.1 · 450.5/461.3 |
| AppKit US | Window | Double-click gap 40 → 15 | 3/3 · 56.0 · 601.1/643.0 | 3/3 · 22.8 · 571.2/620.7 | 3/3 · 0.2 · 485.4/554.3 |

The 12 ms hover trial failed once in three attempts. Zero dwell failed all three.
Each failure recorded an extra early marker and missed the state change. At zero
wheel gap the app reached the requested distance but received one callback
instead of three on every attempt. The six missing wheel callbacks disqualify
that setting. Priming an AppKit click can raise the window above its cover even
when the foreground PID stays unchanged. Those rows measure receipt only.

Zero hold passed the isolated web trials. In an earlier run a zero-hold Brave
click delivered down and up promptly but the click callback and effect arrived
after the next baseline trial had started. Both trials failed ordering. The final
sweep left 400 ms after return between independent browser trials instead of
120 ms. This separation is outside the measurement and absent from the product.
The earlier late callback rules out using zero.

## What the sweep measures

Each trial changes one delay in the native sender. The ordinary build has no timing switch.
A nextest-only thread-local override chooses the normal, reduced or zero setting in
interleaved order. Each trial posts once. No trial retries a missed or uncertain effect.
The mouse and keyboard probes call the native routines directly. Separate service
requests exercise route selection, layout translation, guards and focus checks.

- **HID** moves the physical pointer in the guest or sends a foreground chord. The hover
  control must see a move at least 22 ms before down. Dragging must reach the far end
  before release. Scrolling must reach the requested distance. Text requires both
  Unicode segments in order. Shift+Left must change the receiver's counter.
- **Process** sends the same text and chord straight to a covered application's event queue.
- **Window** posts left clicks at a covered window. AppKit gets a priming pair outside
  the content. The Chromium path sends both activation notices before the click.
  Brave and Electron require trusted callbacks on the intended button, a changed counter
  and an unchanged sibling. A double click must also deliver the second click count
  and the double-click callback.
- **AX** invokes the button's press action and checks its callback and counter.
  It has no native gap to shorten.

The chord sweep isolates posting after translation. The text sweep uses a
cancellation check between parts. Separate service calls test the actual AX
recipient and layout checks. The guest records dispatch, native posts,
responder callbacks, state changes, final release and return. AppKit and the Rust probe use the guest monotonic clock.
The web fixture reports the page time origin plus high-resolution elapsed time.
The harness brackets the conversion to the guest monotonic clock and rejects a
wall-clock offset change of 1 ms or more. No time crosses the VM boundary.

Time to acceptance starts at native dispatch and ends at the last required state
change. It excludes observation, daemon pacing and presentation. Only complete,
ordered successes contribute percentiles. Spacing is the median interval between
posts around the selected delay, including scheduling and sender work. For a drag
the last edge also includes the last interpolation wait. Zero removes the extra
sleep. It does not imply simultaneous delivery. These are small, interleaved
samples on a virtual Mac. Both percentiles use nearest rank. The p95 is the slowest success in each table cell.

The native checks require matching foreground PID, no held input after settlement
and no unexpected key or click at the cover. Addressed routes must leave the
physical pointer still. A cancellation trial requires an unknown outcome and
exactly one matching release. No effect is expected for those trials.

## Keyboard intent

On macOS, `press_key` names a position. For example, `a` is the US A position even
on French AZERTY. `char:a` requests the one unmodified printable position that
directly produces **a** on the active layout. This spelling accepts one scalar
without modifiers. Use `type_text` for literal Unicode, combining sequences and
non-Latin text. No conversion uses the clipboard.

For a layout character, compare the current input source with its keyboard layout,
read Unicode layout data and use `UCKeyTranslate` with dead-key processing enabled.
Reject pending dead keys, missing data, IME fallbacks, ambiguous matches and
multi-character translations. No translation survives a request. Command and
Control letter shortcuts keep their original positions and must still yield the
intended base letter. Enabled symbolic system shortcuts reported by Carbon are
excluded. Application shortcuts also retain their existing menu and selection
checks.

The macOS daemon reads Carbon metadata on the main thread. A blocking caller
can wait up to 250 ms per query. The one-slot queue carries metadata requests only.
A timeout or shutdown cannot leave an input action queued there. Checks for
secure event input, held modifiers and a protected AX recipient require no
new listener. Once a press has been posted, cleanup releases just the keys the
sender pressed. A changed responder or failed check after a partial write ends the
operation with an unknown outcome.

## How to repeat the sweep

Run in a disposable Sky Box macOS guest with the existing desktop QA grants.
Point `MACOS_QA_CHROMIUM_APP` at the Brave app and `MACOS_QA_ELECTRON_ZIP` at
the arm64 Electron archive. Set `MACOS_QA_SUITE=native-timing` and run
`sky-box test -- native-timing`. Release the lease after collecting the records.
The driver changes input sources in the guest. Keep it off the host desktop.

The guest returns `native-trials.json` with the ordered posts and callbacks,
`native-summary.json` with group totals, `native-build.json` with binary hashes
and `native-trace.jsonl` in the [effect trace format](../runtime/macos-effect-benchmark.md).
The driver captures the window counter, sibling, hit test, cover order and pointer
before revealing a covered web page for AX readback. A hidden Chromium renderer
can defer publishing changes to its accessibility tree. The ledger counter must
match the previously captured window title. No activation for readback occurs
inside the timed interval.

## Release and fault controls

The same daemon resolved A and W on US, French and back on US. A physical A
on French produced Q. The direct dead key, absent mapping and mismatched
Command shortcut were refused. Literal combining and non-Latin text arrived
intact, including a layout change between segments. Deliberate window and
same-window focus changes stopped further input. The slow receiver switched
to a second field after 45 ms and that field stayed empty. Secure event input
and pre-held synthetic Shift both blocked a key without releasing Shift.
The editor tests verified select-all, caret movement, and disabled and duplicate
menu refusals. Cancelling after mouse-down or Shift-down released exactly
once in each of three trials per case.

Additional service probes on `d5fbc184` exercised the final keyboard checks.
An ordinary AppKit text view accepted a literal and its key-up. With protected
content enabled on that same view, both key and text requests failed in the
foreground and under a cover. The view stayed empty and recorded no keystroke.
An unscoped recipient check also refused it. Moving focus from inside the
protection getter invalidated the request before either view received a key.

Two successive Down keys followed by literal text reached the foreground
responder. Three US physical replacements cleared the field, each with a
focus click, one empty edit and a Backspace release. French select-all was
refused before the click. Nested editors in Brave and Electron accepted two
segments and then another 100 each. The 100-segment calls took 2.13 and 2.10 s
including observation. These samples do not establish a worst-case duration
at the 1,000-event limit for ordinary requests with or without a named window.

This follow-up run had a separate shortcut failure. AppKit recorded the
expected select-all once, but the service could not verify the write and
returned an unknown outcome. The installed editor suite also stopped at that
case. Neither client replayed it. A diagnostic build traced this to the AX
setter returning an unsupported-attribute error after the fixture queried
protection inside its callback. The fixture now tracks its own test mode in
that callback and checks the real attribute separately. The follow-up native
suite on `4230102e` passed both shortcuts and both menu refusals, as well as
all 87 default timing trials. No production error handling changed for this
fixture correction.

After the retained-element checks landed, AppKit changed the test field's
identity when the fixture withdrew its value setter. All four requests
stopped as stale before a click. The fixture now advertises the same text
field while it waits for a focus click. Separate trials change its identifier.
On `40dbbed2`, the three US clears succeeded, the French shortcut failed
before the click and all four changed identifiers were refused as stale.
All five refusals preserved the field contents with no input callback.
The same run passed 87/87 default trials. Its 24 covered clicks per setting
took 57.2/72.3 ms at the new hold and 92.9/112.9 ms at the old hold (p50/p95).
Four more measured holds under 20 ms succeeded. Short hover failed again
at 12 ms in one of three trials.

In a separate installed-archive Sky Box run, all 17 cross-app drag cases passed.
The foreground and JavaScript drops each produced a single matching receiver
read and no decoy read. All nine cases that started dragging released once,
including cancellation, destination changes, connection loss and process exit.
The remaining eight refused before down. Every case finished with zero held buttons.
This run used the earlier sweep build with unchanged cross-app drag code.

### WebKit editor coverage

An AppKit window hosted a WKWebView with a single visible, focused HTML
textarea. Ordinary MCP Command+A selected all six characters on `fda013c3`.
On both the shared protection change (`3bd0eabb`) and this keyboard build
(`e74f6a77`), the same request returned `ActionUnsupportedForEnvironment`
and left the caret at 2..2. Each test started with a fresh foreground
document. The application reported that textarea as focused. Reading
`AXContainsProtectedContent` returned `kAXErrorNoValue` (-25212), and the
attribute was absent from the 49 published names.

A separate diagnostic build distinguished refusal stages using fixed numeric
codes. On an empty textarea the protection check failed while observing the
shortcut, before keyboard delivery. The subrole had no value. An empty
password input reported the secure text field subrole and stopped at the
system keyboard check. Both controls omitted the protection attribute and
returned the same missing value for it in individual and batched reads.
Neither control received a key event or changed selection.

Under a cover, the same fixture exposed the focused textarea in its document
but no application-level focused element. Both strict MCP and JavaScript
Command+A requests refused and left the caret unchanged. Switching back to
the front changed the selection before the next request, so the foreground
test above used a new document that started in front.

The keyboard recipient check for both `press_key` and `type_text` requires
an explicit false protection flag or an unsupported-attribute error. A
missing value cannot establish that the recipient is safe, even if the
attribute list omits the name. The WebKit probe exercised only Command+A.
The successful nested-editor typing trials used Brave and Electron.

The installed editor suite passed all 76 cases on `e74f6a77` with
the updated WebKit controls. The eight protected-field cases left the
selection unchanged, including four in which the field enabled protection
during a getter. Independent replay checked 4,099 foreground samples and
152 power assertions.

### Limits

These fixtures do not establish timings on physical hardware, in remote desktop
sessions or under host contention outside this VM. The modifier test uses synthetic
Shift. A simultaneous physical press of the same modifier while the sender holds
it is indistinguishable from the sender's own aggregate flag. No system input
monitor was installed. Custom IMEs, user-remapped system shortcuts, hardware Fn
keys and different keyboard types were not exercised on hardware.
