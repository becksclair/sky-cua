# macOS desktop backend

## Status

Partial. Live tests cover a Mac with a single built-in Retina display
(macOS 27.2, Apple Silicon, 2026-11-11) and a disposable guest with a single
1× display (macOS 26.6.2, Apple Silicon, 2026-12-12). The agent cursor
overlay was ported and tested on the Retina Mac on 2026-11-13. It is
documented in [`agent-cursor-overlay.md`](agent-cursor-overlay.md).
The backend supports [opt-in app launch](macos-app-launch.md) by bundle
identifier and [session presence](session-presence.md) through idle sleep
assertions. The [installed JavaScript REPL](../../packages/sky-cua-js/README.md#macos)
can capture and act on a specific window.

## Summary

`sky-cua-macos` is the native macOS implementation of `DesktopBackend`. An
agent can list applications and windows, observe one window as an
Accessibility tree plus a ScreenCaptureKit screenshot, act on elements
semantically, and fall back to CGEvent pointer and keyboard input, through
the same MCP tools the Linux and Windows backends serve.

## Contract surface

Public model in `crates/sky-cua-platform`:

- `SessionKind::Macos` (`macos`).
- `SemanticBackendKind::MacosAccessibility` (`macos_accessibility`).
- `CaptureBackendKind::ScreenCaptureKit` (`screen_capture_kit`).
- `InputBackendKind::CgEvent` (`cg_event`).
- `BackendErrorCode::PermissionRequired` — the operating system has not
  granted a privacy permission the operation needs.

Each backend kind is reported only while its permission is granted;
otherwise the kind is `none` and the doctor report names the missing grant.

Doctor checks added on macOS: `accessibility_permission`,
`screen_capture_permission`, `post_event_permission`, `windowing_backend`,
`display_topology`.

Identifiers callers can rely on:

- `WindowInfo.window_id` is the decimal `CGWindowID`; `DisplayInfo.display_id`
  is the decimal `CGDirectDisplayID`; both report backend `macos-coregraphics`.
- `AppInfo.app_id` is the bundle identifier when the process has one, else
  the owner name.
- Element `backend_ref` values have the form `ax:pid=<pid>;gen=<n>;idx=<n>`
  and are valid only for recent tree reads of that process. The format is not
  stable.

Diagnostics specific to this backend:

- `AccessibilityTreeTimedOut` marks a useful AX tree interrupted by a deadline.
  Desktop `observe` includes the bounded, filtered projection in the text
  response even when the client receives an image.
- `AccessibilityTreeTruncated` marks a traversal limit or a skipped unverified attachment.
  Both conditions leave `semantics_complete` false. The separate
  `projection_truncated` flag describes client filtering and paging.
  A CoreGraphics fallback title alone never counts as AX text.
- `AccessibilityWebContentMissing` marks a Chromium or Electron window whose
  complete tree has no page content after any activation attempt. The
  window's own controls remain usable and `semantics_complete` is false.
  Dialogs and panels are exempt because they can have no page.
- `AccessibilityWebActionsMissing` marks a page whose enabled buttons and
  links are all exposed without a press action. `semantics_complete` is
  false. Observe again, because a renderer can publish its actions late.
- `WindowFocusVerified`: a targeted capture's window was already focused.
- `WindowCapturedInPlace`: a targeted capture's window was not focused and
  was captured where it is.
- `ProcessTargetedInput` reports keyboard or supported pointer input posted
  to the target process without requesting foreground activation.
- `WindowOrderChanged` means the target was above a previously higher
  normal-layer window after an element action or a process-targeted pointer
  input. Background keys are not followed. The order is compared before the
  response and sampled every 50 ms for another 2 s. A raise seen after the
  response is reported once, by the next successful desktop action or window
  capture the service answers, for any client, and names the raised window.
  Listing windows does not report it. While one is still possible the
  action's message says so. A refused action leaves the sampling in place,
  and bringing the window forward on request ends it. Raises after 2 s, or
  after an action that was abandoned at the service's request deadline, are
  not reported. A raise that was about to be reported is lost if that call
  is cancelled, and the call then returns `CuaActionOutcomeUnknown`.
- `ProcessTargetedInputUnavailable`: input for a window that is not focused
  was not posted to its process, with the reason in `details`; the window
  was brought to the front instead.

On macOS, eight desktop MCP tools (`activate_window`, `desktop_keyboard`,
`desktop_pointer`, `desktop_action`, `desktop_semantic`, `desktop_scroll`,
`desktop_toggle`, `desktop_set_value`) expose the optional macOS-only boolean
field `background_only`; the seven action tools other than `activate_window`
also expose `include_observation`. Other platforms keep their existing schemas.
`setup_desktop` with operation `accessibility` requests every missing
permission.

## Behavior

**Coordinates.** Accessibility, CGEvent, and the CoreGraphics window list
share one space: global points, top-left origin. That is `desktop_logical` on
macOS. A capture carries the desktop rectangle it covers and one scale factor
(display backing scale and model-image downscale folded together), so
converting between model-image pixels and desktop points is a subtraction and
a multiplication in `coords.rs`. AppKit geometry is never used.

Both `observe` and `get_app_state` report element bounds in `stream_pixels`
when a pixel mapping exists. The origin is the captured rectangle, which
can differ from the target window frame. Without a mapping, bounds stay in
`desktop_logical` points. The AppShot's top-level bounds remain in points.

**Windows and applications.** CoreGraphics supplies visible normal-layer
windows and candidate floating and modal panels. Accessibility must confirm
an independent panel. Small untitled helper surfaces remain available for
ownership checks and are omitted from the document list. Application
entries use the window owner's process ID. A selector must match every
field it supplies. A `name` that equals an application's name, bundle ID or
executable name outranks one that is only contained in them, a `name` matches
a window title only when no window matches it by application identity, a
`window_title` matches as a case-insensitive substring, and a
selector that matches no on-screen window is an
`InvalidRequest`, never a fallback to the focused application. Focus requires the
front process and its AXFocusedWindow to agree. A focused sheet belongs
to its verified parent. Without Accessibility, frontmost observation
returns `PermissionRequired`.

**Window identity.** The backend correlates a `CGWindowID` with an AX window
by matching all four frame edges within one point in one process. A
distinguishing title can resolve a frame tie. Stacking order and AXMain
cannot. A tree read retries once with a fresh window list if correlation
fails. Unresolved ownership gives `AccessibilityCoverageLimited`.

Each sheet or popover needs a bounded AXParent path to its owner and
a unique same-process server frame. When a server surface lacks an AX
window, the backend searches for attachments under controls such as buttons
(up to 250 children per node and 1,500 descendants per surface). A capped
search blocks its owner if a surface remains unaccounted for after all
windows and sheets have been checked. Only the innermost attachment
accepts input. When several branches qualify, focus must identify one.
A point must also lie in its bounds and hit its AX subtree.
This includes the current pointer position for a wheel with no point.

An independent panel keeps its own window ID. AXModal blocks input to
other windows of the process. A floating non-modal utility leaves other
windows usable. Reobserve after a change to the active attachment, parent
relationship, AX identity, server ID, attachment frame or modal state.

**Accessibility.** Every AX call is synchronous IPC into the target
application, so none runs on a tokio runtime thread. Each target process has
its own worker thread, created on first use and exiting after 30 s idle. A
1 s AX messaging timeout bounds each call, and the tree read honours a
wall-clock budget, returning the partial tree when it expires. A lane that
does not answer within its deadline plus a grace period is abandoned and the
next request for that process gets a fresh lane, so an unresponsive
application stalls only itself. A request whose caller is cancelled abandons
its lane the same way. Trees are capped at 1500 elements and
250 children per node, and either cap is reported as
`AccessibilityTreeTruncated`; text readback is capped at 4096 characters.
Attributes are read in batches, with role-specific attributes in a second
role-gated batch. Scroll bars report their position as a numeric value on
the unit interval.

A Chromium or Electron window can expose a large toolbar while its web
content is dormant. A complete walk with no `AXWebArea` or a walk that
finds an empty one can trigger activation. A cap elsewhere in the tree
does not invalidate an observed empty area. A timeout skips activation.
The backend reads the application's `AXRole`, tries
`AXManualAccessibility` and `AXEnhancedUserInterface`, and re-reads within
the observation budget. A partial re-read wins if it returns more elements.
On a tie, a capped re-read can win by returning more web content without
timing out. An accepted write suppresses further activation
attempts for that process generation. A role and bounds can appear before
the renderer advertises a click action. Refresh the observation in that case.

**Capture.** ScreenCaptureKit captures one window's own content (independent
of occlusion, no shadow, no cursor) or one whole display. A window with
attachments uses a filter including only the owner and verified attachment
IDs. The reported `logical_rect` covers their union on the selected display.
`source_logical_rect` records the full owner frame for movement checks.
The single-window path reuses shareable content for up to 5 s when a
fresh CoreGraphics read confirms the
window is still on screen, owned by the same process, and at the same frame.
A capture never activates its window or changes the window order.

**Dedicated AppShot capture.** A service advertising `appshot_capture.v1`
accepts `appshot_capture` with a fresh `request_id` and either a `target`
(prefer `pid` and `window_id` together) or `frontmost: true`. Both selectors,
neither, missing or ambiguous windows, and a mismatched PID are invalid.
The service checks the resolved PID again before capture, even for
pixel-only requests, so a reused window ID cannot select another process.
MCP `observe` uses the same handler. A successful response names the owner
and window, reports window scope and image dimensions, and includes the
private image's content reference. Pass `appshot.appshot_id` and
`appshot.action_snapshot.snapshot_id` with the projected element index to
`execute_action`. Observe again after the window or attached sheet changes.

Discovery is independent of permission. Without Screen Recording, capture
returns `PermissionRequired`. Without Accessibility, frontmost selection
also returns `PermissionRequired`. An explicit window can still yield pixels
with `ax_status: unavailable` and diagnostics. A fallback window title
does not count as AX text. Setting `flags.include_ax_text` to false skips
tree collection. A successful read with no text reports `empty`. A partial
read can return useful text while `coverage.semantics_complete` is false.
Pixels and AX share a snapshot ID but are sampled independently, so the
service cannot promise an atomic frame. It reports what it checked instead.

**Observation status.** The service samples the window before and after each
window read. The sample covers the service process, the login session and
grants, the owning process and its start time, the window frame, the on-screen
surfaces of the process, the displays and, if a preview of the window is live,
its repaint count.

A read is discarded with its image file and AX references if the process,
grants, displays or window frame changed, if a sheet or popover of the window
changed, or if a `frontmost` window lost focus. A repaint or AX change during
the read discards it once, because an animated window may never hold still.
The service then reads the window again, up to three times in all and only
while another read fits the request deadline. Input is never repeated. The
previous AppShot stays current until a new one is published. Screen Recording
is checked before the read and again just before publication. If it was lost in
between, the request fails with `SnapshotStale` instead of reading again.

`appshot.observation` carries the result:

| Field | Meaning |
| --- | --- |
| `confidence` | `verified` when pixels and AX were corroborated as one state, otherwise `unverified` |
| `reuse` | `revalidate` when input is possible, `read_only` without Accessibility |
| `causes` | What was missing for `verified` |
| `rejected` | The cause of each read that was discarded before this one |

`verified` needs all of these:

- a live preview of the same window
- a screenshot equal to the preview's newest frame
- a second AX walk with the same elements
- another screenshot, requested 50 ms after that walk and equal to the same
  frame, because a preview sends nothing while its window is still
- no repaint or AX notification from start to finish

Chromium windows, partial trees and windows with a sheet or popover never
qualify. No MCP or JavaScript request opens a preview, so their AppShots
report `unverified` with `frame_fence_unavailable`, and `consistency` stays
`partial`. The [research note](../research/2026-12-macos-appshot-fence.md)
has the measurements.

Ordinary title bar buttons can also prevent `verified`. In the macOS guest
tests, screenshots and preview frames drew the buttons of an unchanged window
differently. The comparison is exact and excludes no region, so such a window
stays `unverified`.

`verified` limits how far pixels and AX can disagree. It does not prove that
they were sampled together. An app that changes AX before the read and paints
only after the second screenshot can still look steady. No status authorizes
input. Before every action the service checks that the process, grants and
displays still match the AppShot, and the backend checks the exact target again.

**Earlier input.** `effect_unconfirmed` means that the AppShot may predate the
effect of an input already sent to that process. An input counts from its first
possible write, so a refusal that sent nothing changes nothing.
Asking macOS to bring a window forward counts as a possible write, even if a
later check stops the action before it sends a click.

- An input that may have been written but never returned success stays
  unconfirmed until the process exits. This covers errors, timeouts and
  cancellation. A later input never clears it.
- Cancellation before the action has returned its proof leaves the input
  unconfirmed. If the proof was already returned and only the answer to the
  caller is late or lost, the proof stays valid for later AppShots. The caller
  still gets `unknown` or no answer, and the input is never repeated.
- While a preview is live, every earlier input needs proof: the action read its
  effect back, and the matching preview frame was shown after that. A completed
  call or an acknowledgement is not proof.
- Without a preview nothing can show an effect. `frame_fence_unavailable`
  already says so, and an input that returned success adds no cause.

The service tracks each window separately. Only a later input to the same
window, with its own proof, replaces one that returned success without proof.
Text and slider values, verified scrolling, selections, verified editor
shortcuts and presses with an expected `effect` are read back. Other presses,
clicks, menu actions, drags, physical input and ordinary scrolling are not. A
checked press that does not return `verified` counts as an input that never
returned success. In a sequence, each step proves only its own press.

After an input that is not read back, a previewed window can stay unconfirmed
although it already shows the effect. This also happens if the window painted
the effect before the readback and has not painted since. For each process the
service keeps the 16 windows last written to. It merges older ones, which can
keep the cause until the process exits but never clears it. An input without a
known recipient counts against every previewed window until the service
restarts.

The service removes temporary capture files and keeps the published image
in a private runtime directory (0700, files 0600). Its reference expires
after one hour. Later captures reclaim up to 128 expired files at a time.
The image lifetime does not extend the validity of an action snapshot.

**Background-only actions.** Pass `background_only: true` on a desktop MCP or
Darwin JavaScript action to forbid foreground fallback, focus changes, window
raising, physical pointer movement, global input, cursor feedback, and
automatic sleep assertions. Dispatched strict actions require
`mac.background_only.v1` on the actual dispatch connection (including after
reconnect); locally early-refused calls (MCP `desktop_action press` / press
steps, MCP `drag_between`, and JavaScript `drag_between`) return
`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` immediately before transport.

| Operation | AppKit | Brave / Chromium | Electron | WebKit / Safari | Callers (`MCP` / `JS`) |
| --- | --- | --- | --- | --- | --- |
| Slider `set_value` | Allowed (verified writable numeric `AXSlider`, AX value readback) | Allowed only when a writable numeric `AXSlider` exposes matching AX readback (unverified in QA; non-writable controls refuse) | Allowed only when a writable numeric `AXSlider` exposes matching AX readback (unverified in QA; non-writable controls refuse) | Allowed only when a writable numeric `AXSlider` exposes matching AX readback (unverified in QA; non-writable controls refuse) | `desktop_set_value` / `set_value` |
| Vertical `scroll` (`up`/`down`) | Allowed (unambiguous pane with writable vertical `AXScrollBar` and one measurable document) | Allowed (named fully visible single-column text region with >1.5 pt clearance; row reveal + sampled row movement) | Allowed (same named-region rules as Brave) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | `desktop_scroll` / `scroll` |
| Editor shortcuts (`Cmd+A`, `Cmd+Up`, `Cmd+Down` caret-only, `Ctrl+A` first-line caret) | Allowed (focused unprotected native `AXTextArea` in inactive key window, single `AXSelectedTextRanges` entry) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | `desktop_keyboard` `press_key` / `press_key` |
| Typing & single lowercase ASCII letter | Allowed (same focused writable unprotected native `AXTextArea`; <=4,096 UTF-16 units, <=12 segments of <=20 units) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | `desktop_keyboard` `type_text`, `press_key` / `type_text`, `press_key` |
| Primary click | Refused (`Sky cannot verify a covered click through Accessibility`) | Refused (`Sky cannot verify a covered click through Accessibility`) | Refused (`Sky cannot verify a covered click through Accessibility`) | Refused (`Sky cannot verify a covered click through Accessibility`) | `desktop_pointer` `click` / `click` |
| Secondary click | Refused (`Sky cannot verify a covered menu without activation notices`) | Refused (`Sky cannot verify a covered menu without activation notices`) | Refused (`Sky cannot verify a covered menu without activation notices`) | Refused (`Sky cannot verify a covered menu without activation notices`) | `desktop_pointer` `secondary_click` / `perform_secondary_action` |
| In-window drag | Refused (`Sky cannot verify a covered drop without activation notices`) | Refused (`Sky cannot verify a covered drop without activation notices`) | Refused (`Sky cannot verify a covered drop without activation notices`) | Refused (`Sky cannot verify a covered drop without activation notices`) | `desktop_pointer` `drag` / `drag` |
| Pointer `move` / hover | Refused (`Sky cannot trigger hover in a covered window without physical pointer motion`) | Refused (`Sky cannot trigger hover in a covered window without physical pointer motion`) | Refused (`Sky cannot trigger hover in a covered window without physical pointer motion`) | Refused (`Sky cannot trigger hover in a covered window without physical pointer motion`) | JS `move` |
| Cross-window `drag_between`, activation, indexed AX / checked press, sequences | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | Refused (`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`) | All corresponding MCP tools and JS methods |

For inactive AppKit windows the installed suites cover both callers on writable
numeric sliders, vertical scroll panes, editor shortcuts, text insertion, and
pointer/activation refusals. Use `desktop_scroll` with the pane's
`element_index`, or JavaScript `scroll` with image coordinates in one
unambiguous pane. A direct scroll requires one measurable document and a
writable vertical AX scroll bar. Sky checks that both moved in the requested
direction and sends nothing at a confirmed edge. Use `desktop_keyboard` with
`operation: "press_key"` or JavaScript `press_key` to change the selection in
the existing editor. For Brave and Electron, target the index of a named, fully
visible scrolling region in one document with a single column of aligned text
rows. The Accessibility tree must split into rows at just one parent. Wrappers
with one child are fine. An inner list can otherwise supply every visible row
while its siblings are clipped to the edge of the outer list. The region must
clear the page and enclosing containers by over 1.5 points on all four sides.
Give JavaScript a point near the start of the text within every row’s width.
Sky reveals a clipped row and verifies the direction of movement against the
sampled visible rows. Ambiguous columns, clipped regions, unconfirmed edges,
whole pages, and unsupported actions return
`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` before input. Permission (`PermissionRequired`)
and stale observation (`SnapshotStale`) errors remain distinct. After a
possible write, an unverified or interrupted outcome returns
`CuaActionOutcomeUnknown` on desktop MCP and `SKY_CUA_ACTION_OUTCOME_UNKNOWN`
on Darwin JavaScript, without replay. Background-only actions neither request
nor extend automatic sleep prevention. Sky verifies the AX value for sliders
and AX scroll/selection/text state for scrolls and edits, but an app can react
independently. The
[JavaScript guide](../../packages/sky-cua-js/README.md#background-only-actions)
describes the readback and window-order limits.

**Typing under cover.** In an inactive AppKit window, both desktop MCP
(`desktop_keyboard`) and Darwin JavaScript can use `type_text` for short
plain text and `press_key` for one unmodified lowercase ASCII letter. The
app's key window must already have the observed, writable, unprotected
text area focused. Sky reads the current text and selection through
Accessibility. It accepts editors of at most 4,096 UTF-16 units and up to
12 text segments of at most 20 units each, keeping surrogate pairs intact.
Control characters, line separators and AppKit function keys are refused.
A letter must map to its own unmodified key on the active layout.

Each segment is a single process-targeted key pair. Sky checks the
recipient, protection, text and selection between pairs. The installed
AppKit fixture covered wrapping and replacement of a selection on both
clients. A changed responder, a new key window or protection after the
first insertion stopped the suffix. Cancellation or a lost client can
also leave a prefix in the editor. After an uncertain result, observe
again before deciding how to continue. Never replay the original request.

**Actions.** By default Sky tries semantic AX actions first, including focus, press, toggle,
expand and collapse, select, value writes, the context-menu action, and named
actions. A plain single left click on an element is an AX press. Other
requests fall through to CGEvent input, delivered in one of two ways.

Keyboard input for a window that is not focused is posted to that window's
process with `CGEventPostToPid`. The window stays where it is in the window
order, the user's frontmost application keeps key focus, and the real
pointer does not move. This covers `type_text`, and `press_key` for a chord
that holds neither Command nor Control. Two conditions fall back to the
foreground path, each with a `ProcessTargetedInputUnavailable` diagnostic:

- The window is not its application's `AXFocusedWindow`. A process hands
  posted key events to its own key window, so input for any other window of
  that application would be typed into the wrong one.
- Accessibility could not confirm that, for example because the grant is
  missing or the window could not be correlated.

Four Command and Control shortcuts have a background route. They
require the observed app's exact key window and a focused,
nonsecure native `AXTextArea` with a writable, single selection. The
backend compares the editor, range, character count and menu bindings
against the observation, then checks window ownership, dialogs, focus
and permissions again before sending input.

| Chord | Background behavior |
| --- | --- |
| Command+A | A unique enabled A equivalent with the `selectAll:` identifier permits setting `AXSelectedTextRange` to the full UTF-16 range. This changes the selection directly. It does not run the menu handler or send a key. |
| Control+A | With a caret on the first line and no matching menu equivalent, post one A down/up pair with Control flags to the process. The AppKit fixture moved the caret to offset zero. |
| Command+Up | With a unique enabled `moveToBeginningOfDocument:` menu equivalent, set `AXSelectedTextRange` to a caret at offset zero. A nonempty selection collapses there too, as in the foreground. This bypasses the menu handler. |
| Command+Down | With a caret and a unique enabled `moveToEndOfDocument:` menu equivalent, set `AXSelectedTextRange` to a caret at the UTF-16 character count. This bypasses the menu handler. |
| Other chords, Chromium and Electron | Ordinary actions retain foreground delivery. Background-only actions refuse before input. The Electron fixture handles Command+J, Control+J, Command+Down and Command+Up as application bindings after activation. |

Command+Up requires the AppKit Up Arrow character (U+F700), virtual key
126, glyph 104 and Command alone. Command+Down requires U+F701, key 125
and glyph 106. In a native editor, a partial, remapped, disabled or
duplicate equivalent refuses the chord even in the foreground. An absent
equivalent or focused sheet keeps the guarded foreground path. So does
Command+Down with a nonempty selection. The background effect covers
the caret position only. It promises no scrolling or other responder
side effects.

**Covered pointer input.** Desktop MCP and Darwin JavaScript refuse primary
clicks, secondary clicks and drags before input in background-only mode across
AppKit, Brave, Electron and WebKit windows. A trial Accessibility press changed
a checkbox in Brave and Electron while the observed accessibility state still
showed the previous value more than two seconds later. Ordinary window-targeted
pointer delivery can send activation notices, which strict mode forbids.

The installed `background_only` and `background_pointer` suites check zero
effects for those refusals across AppKit, Brave and Electron, including browser
controls, embedded documents and cross-document drags. `background_pointer`
also checks an unchanged exposure without input, separate ordinary covered
gestures and foreground and inactive Accessibility presses. These controls
establish that the fixtures respond. They do not authorize a retry.

With `background_only: true`, neither caller can take the foreground path.
The installed `background_editor` suite checks each of the four chords
against the foreground selection and an ordinary covered control in the
same AppKit editor. Both desktop MCP and Darwin JavaScript matched those
selections, including Command+Up from a multiline selection. Control+A
uses a process key pair and requires the same inactive key editor throughout.
Missing or ambiguous bindings, protected editors and cases needing activation
refuse before input. Changed observations remain stale. After a possible
write, an interrupted or unverified selection has an unknown outcome.

For background-only typing and selection shortcuts, the editor must expose
exactly one range in `AXSelectedTextRanges` matching `AXSelectedTextRange`.
Sky checks this at observation, before input or a no-op, and at readback.
In an AppKit fixture, the singular range alone hid a second selection.
An empty or malformed list cannot establish one selection. These reads
are separate, so they cannot make an edit atomic.

Ordinary shortcuts still accept a consistent singular range when the
editor explicitly reports the list attribute as unsupported. In that case
Sky cannot detect a hidden second selection. A missing value for the list
is ambiguous and blocks both shortcut paths.

An ordinary AppKit text view can mark its content as protected without
changing its role. Keyboard delivery, shortcut validation, semantic `set_value`,
and observation check `AXSubrole` (`AXSecureTextField`) and
`AXContainsProtectedContent`. Before ordinary key delivery, the shortcut path
rechecks protection after the last selection and menu reads, then confirms the
focused editor and window. A true or malformed flag blocks input. A false flag
or an explicitly unsupported attribute (`kAXErrorAttributeUnsupported`) permits
the remaining checks.

When `AXContainsProtectedContent` returns `kAXErrorNoValue` on a non-secure
element, Sky reads the element's attribute catalog via
`AXUIElementCopyAttributeNames`. Only when the catalog reads cleanly, includes
`AXRole`, omits `AXContainsProtectedContent`, and the element's `AXSubrole`
remains non-`AXSecureTextField` (confirmed again after reading the catalog) is
the missing value treated as unsupported rather than protected. WebKit and
Safari ordinary `<textarea>` and `<input type="text">` controls satisfy this
rule, so foreground `type_text`, `press_key`, and selection shortcuts
(`Command+A`, `Command+Up`, `Command+Down`) work cleanly on ordinary WebKit and
Safari editors while WebKit `<input type="password">` controls (initial,
toggled hidden <-> visible -> hidden, or dynamically flipped from text to
password) continue to report `AXSecureTextField` (plus `IsSecureEventInputEnabled`)
and are refused. Covered WebKit editors remain refused in `background_only`
mode because they sit inside `AXWebArea` rather than a native AppKit responder
path.

A page can show a password by turning its field into an ordinary text field.
WebKit then drops `AXSecureTextField`, and nothing else in Accessibility tells
that field from any other. It is still the same Accessibility element, so the
service remembers every element that any read has reported as
`AXSecureTextField` and keeps treating it as protected: observation withholds
its text, and typing, keys and `set_value` are refused. The memory holds the
4,096 fields read most recently and ends with the service process. A field that
already showed its text when the service first saw it reads as ordinary text,
and so does a page that swaps in a different element. `AXContainsProtectedContent`
is not remembered, because an application that clears it says that the text is
no longer protected.

In observation, confirmed protected elements (`AXSecureTextField` or
`AXContainsProtectedContent == true`) carry `state_flags` `"password"`, while
elements whose protection cannot be verified (for example, `kAXErrorNoValue`
when the attribute catalog lists `AXContainsProtectedContent` or fails to read,
a malformed flag, or an unreadable subrole) carry `"protection_unknown"` instead
of `"password"`. Both suppress `value` and `text.content` (`content_suppressed:
true`) and withhold `set_value` and `select_text`. The installed
`webkit_foreground` suite verifies both desktop MCP and Darwin JavaScript across
WKWebView and Safari 26.6.2.

`ShortcutEffectVerified` records a matching selection readback or an
already satisfied destination with no dispatch. The backend refuses
disabled, duplicate or unrecognized bindings and incomplete AX reads.
If the menu exceeds the scan budget (512 children or 220 ms), only an
already foreground editor can keep its ordinary keyboard path. Even on
fallback, a change to the observed editor, binding or selection during
activation requires a fresh observation. A failure after dispatch,
including an unexpected selection or timeout, returns
`CuaActionOutcomeUnknown`. Observe again and do not repeat the chord.
A custom responder can interpret Control+A differently.
The readback verifies the range only. App state can change between the
last check and dispatch.

The inactive AppKit fixture ignored a process-posted Command+A and
showed no selection change after a menu press. Its foreground reference
selected all nine UTF-16 units, including a non-BMP character. Control+A
moved the caret from offset five to zero. The foreground Command+Down
menu action moved it from five to nine. The covered editor recorded the
same range after one AX write, with its text and sibling unchanged.
The foreground Command+Up menu action collapsed an eight-unit selection
across a non-BMP character and a line break to offset zero in a three-line
editor. It did the same for a caret on the last line. The covered editor
recorded both ranges after one AX write each, with the text unchanged.
The covering app samples order and pointer position through settling
and records focus loss and unexpected keys.

Set `MACOS_QA_ELECTRON_ZIP` to an Electron macOS arm64 archive and run
`just verify-macos-smokes shortcuts` in Sky Box for the debug build.
Also set `MACOS_QA_ARCHIVE` to a Darwin standalone archive to run the same
suite through the installed launcher. The guest runner starts the installed
service executable directly and checks the socket peer, executable path,
manifest hash and existing grants. This does not test service autostart.

A left click on a window that is not focused, single or multiple, is posted
to the window's process as mouse events addressed to that window: its window
number, and the click's location in the window's own coordinates. Setting
that location needs `CGEventSetWindowLocation`, which is not public API; it
is resolved at run time, and without it the click takes the foreground path.
What else the click needs depends on the application:

- When a Chromium browser or Electron app is in the background, the
  backend posts an AppKit activation notice naming the window, then a
  deactivation notice, **both before mouse-down**. This sends one ordinary
  click without a priming click or a Command modifier. The notices go to
  the target process. They do not ask macOS to bring it to the front.
  If the app is already active or the frontmost PID is unknown, the
  backend skips the notices. If the user activates the app between
  notices, the backend skips deactivation.
- Any other application acts on it only while it believes it is active and
  the window is key. The backend sends it an "activated" event, posts a
  click addressed to the window but 40 points outside it to make the window
  key, delivers the click, and sends "deactivated". No view receives the
  outside click. A click at the window's `AXActivationPoint` could trigger a
  custom view that advertises no accessibility action.
  The requested click raises the window above the covering application,
  which keeps focus, and the response reports `WindowOrderChanged`.
  Sky uses the foreground path and reports `ProcessTargetedInputUnavailable`
  for a back window of the active app or a window that lacks an internal
  `AXActivationPoint`. The same applies to a pop-up or menu button, because
  the final deactivation would close its menu. Sky also takes this precaution
  if Accessibility cannot identify the control at the point, including when
  a sibling window covers it. The foreground path rechecks the recipient
  after activation and refuses the click if the pointer would miss.

If the application returns a generic failure or times out after Sky sends
`AXPress`, the result is `CuaActionOutcomeUnknown`. Observe again before
retrying. Sky does not send a second, physical click. A control that lacks a
press action can still use the coordinate path.

An element press keeps an ordinary covered control in place. A control that
opens a menu is different: AppKit raises the window that owns the menu while
it tracks, with or without Sky CUA, and leaves it raised after the menu
closes. The backend reports this and does not reorder windows to hide it.
See the [covered control measurements](../research/2026-12-macos-desktop-probes.md#covered-appkit-controls-and-menus).

These events leave the physical pointer in place. In the
[Brave and Electron fixtures](../research/2026-12-macos-desktop-probes.md),
element presses and coordinate clicks both kept the covering app and a
same-process sibling above the target. Apps can react to activation
notices or bring a window forward themselves. Check the result of the
action and any `WindowOrderChanged` diagnostic.

A single secondary click or drag can also use an inactive Chromium or
Electron window. Both endpoints must lie in one document measured by
Accessibility. A drag from page content onto native controls is refused
before mouse-down. The [gesture probes](../research/2026-12-macos-gestures.md)
verified a covered page menu and an in-document token drag. On macOS 26.6.2, controlled [covered-route probes](../research/2026-12-macos-gestures.md#other-covered-routes)
confirmed hard OS, AppKit, CoreDrag and browser barriers for the remaining
covered gestures: every route that opened a native AppKit context menu
(`NSMenu.popUpContextMenu`, `NSView.menu` or `AXShowMenu`) raised the owner
window above the cover; AppKit `NSDraggingSession` drags cancelled inside
`CoreDrag` without physical button state (and primed plain-view drags raised
the owner); and covered hover required WindowServer's private per-launch
tracking number in AppKit, while Brave and Electron delivered zero DOM hover
or move events under cover even immediately after a covered click reached the
renderer. Coordinate pointer hover, AppKit secondary clicks and AppKit drags
therefore stay foreground in ordinary mode (reporting
`ProcessTargetedInputUnavailable`) — while an element-targeted `AXShowMenu`
in ordinary mode runs through Accessibility and reports `WindowOrderChanged`
when it raises its owner — and all of those routes refuse before dispatch with
`SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` in strict background-only mode (native
sliders keep their verified `AXValue` route). Activating a covered window can
raise it and change hover under the old pointer even before the physical move
arrives.

For a window-scoped drag, both routes check the window ID, frame, process
generation and foreground application during the hold. Background delivery
requires the target app to stay inactive. Physical input requires it to
stay in front. Sky checks every planned point inside the window before
moving the pointer and again before pressing. A covering panel blocks the
drag. An attached dialog confines the whole path to that dialog.

During the hold, Sky checks the next point against the current window
list. On an ordinary window, each edge may follow the distance already
dragged in that direction, allowing title-bar moves and edge resizes.
If a window snaps to a new size or preserves its aspect ratio by moving
an edge farther, Sky stops the drag and releases the button early.
Attached surfaces and their parent frames must stay fixed. These checks
cannot distinguish a matching external movement from an intentional one,
verify a drop handler or establish the destination of a cross-window drag.

A changed target or cancellation stops further movement. Physical input
posts one release at the last posted point. Background delivery attempts
one release there if the original process still exists. After mouse-down,
an interruption returns `CuaActionOutcomeUnknown`. A successful post also
requires observation to confirm the effect. Never retry an uncertain gesture.
Both drag routes use [fixed pacing](../research/2026-12-macos-gestures.md#pacing-and-interruption)
and ignore `duration_ms`.

Use [`drag_between`](../research/2026-12-macos-cross-drag.md) for a transfer
between two visible apps. It requires two consecutive exact-window observations,
a clear physical path and the `mac.drag_between.v1` capability. The original
`drag` still binds both points to a single observation.

For a checked foreground press, observe a specific PID and window ID on
the same session. Use desktop MCP `desktop_action` with `operation: "press"`,
both IDs, the AppShot and snapshot IDs, the index and an `effect`.
Darwin JavaScript accepts the same predicate on `press` and `perform_action`.
The dispatch connection must advertise `mac.effect.v1`. The client never
falls back to an unchecked write. This path excludes dialogs, background
delivery and editor selection, which retain their separate policies.

An effect specifies the complete `window_title`, or an observed control's
`value` or `selected` state with its own `element_index`. Use a boolean for
selection and exact strings of 1–256 UTF-8 bytes for titles or values.
For a title check, the observed window server title and the live Accessibility
title must agree before the press. Apps that expose different titles through
these APIs require a different predicate.
The verifier subscribes before dispatch, checks the observed baseline
and refuses an already matching or changed state. After one possible
write, the first targeted read runs immediately. A matching notification
wakes a pending check. Silent applications get a targeted fallback every
16 ms. Verification stops after 96 attempts or at the original deadline,
including queue time. The MCP checked press budgets 1.5 seconds.

Only an identity-checked transition to the expected state returns
`verified`. A button can rename or disable itself during the press if the
requested evidence remains independently verifiable. The window and its
frame stay pinned. A move, resize, or change of focus after dispatch can
leave the outcome unknown. A receipt records read counts and a local serial, without
returning observed values or creating a new action snapshot. If the
effect is unknown, stop and observe again without replaying the input.
If no safe predicate exists, end the plan for a fresh observation.
Unchecked presses retain their dispatch acknowledgement. The implicit
Darwin JS 100 ms delay applies only to unchecked actions. Configured
pacing still delays the reply after success and releases the writer
before waiting. Every later request revalidates its own snapshot.

For ordinary desktop MCP input, `notifications/cancelled` withdraws only
the matching call on that connection. Killing the MCP client or closing its
response reader also stops work. A caller can still end its request input
and wait for a reply. Queued work sends no input. Once a write might have
landed, cancellation stops later text segments or drag movement and reports
`CuaActionOutcomeUnknown` when a reply is possible. The service keeps the
desktop queue locked through release and cursor cleanup. It never replays
the action. A completed write cannot be undone.

In ordinary mode for an unfocused window, the backend can scroll an AppKit
scroll bar or reveal a clipped Chromium or Electron row through Accessibility.
It reads back the effect. At a known boundary it sends nothing. If no suitable
route is found, `BackgroundScrollUnavailable` explains the foreground fallback
in ordinary mode; with `background_only: true`, Sky instead refuses before
input with `SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` and never posts a wheel event.
An uncertain write is never retried.

When a row shrinks to a sliver at the edge, the reported distance is
a lower bound. It excludes the part of the row that might still be
visible. A nested list can move independently of the requested region.
Strict scrolling rejects that layout even when only a single pixel of
an outer row is visible next to the inner list.

The installed `background_web` suite exercised strict scrolling through desktop
MCP and Darwin JavaScript with Brave and Electron. A numbered row moved in the requested
direction while the target remained fully covered, with no change to the
outer page, sibling or foreground. Chromium can defer a DOM scroll event
while covered. After the two-second settling period and independent AX
readback, the fixture exposed a strip of the window to check exactly one
corresponding inner-list event. Exposure alone produced none. The product
never changes the cover or repeats a scroll to obtain a callback.

Ordinary Electron scrolling can return `CuaActionOutcomeUnknown` when the
entire window is covered. In matching tests before and after the strict
scrolling change, all five ordinary MCP requests on each build had unchanged
Accessibility positions after two seconds. Each moved once when part of
the window became visible. Do not retry an uncertain scroll.

For the ordinary Electron MCP comparison and page setup only, the fixture
leaves the rightmost 350 points of the 720-point window visible. The scroll
point and all numbered rows stay covered. All strict trials, including the
no-input controls, keep the whole window covered through readback.

An ordinary scroll can address a retained element behind another window
of the same app. If that sibling covers the point, Sky must still match
the element's observed frame and identity and verify the covering window.
Before a physical wheel event, the target window must come forward and
the point must hit the intended element or its descendant.

Other secondary clicks and drags use the HID tap, as do pointer moves,
physical scrolling, the `set_value` fallback and foreground-only chords. Posted moves did
not trigger hover in the covered fixtures. Keyboard input that names no
window goes to the current focus. Bringing an unfocused window forward is
reported with `ProcessTargetedInputUnavailable`.
If the target window is gone the action fails with `SnapshotStale`, and if
it cannot be brought to the front it fails with
`ActionRequiresPhysicalInput`. When a HID request names a window and a
point, the backend checks the system-wide Accessibility hit at the start
point against the exact AX window, even if it is already focused.
If another window covers the point, the backend refuses the input with
`ActionRequiresPhysicalInput`. A missing grant or failed AX correlation
also stops delivery. For input posted at a point, a window that moved or
was resized since its snapshot's window capture is also `SnapshotStale`,
because the point was taken from the old frame; keyboard input has no point
and is not affected. A reply lost after a write was sent is
`CuaActionOutcomeUnknown`, because an AX press that opens a modal sheet does
not reply until the sheet closes.

**JavaScript window actions.** The installed Apple Silicon REPL exposes
[`@heliasar/sky-cua`](../../packages/sky-cua-js/README.md#macos). Discovery uses
`list_windows` and per-operation `mac.*` capabilities. `mac_appshot` takes an
exact window ID and PID, or the frontmost window, and associates a new
observation with the caller's session. `mac_action` resolves that observation
inside the desktop queue. The service supplies the original pixel transform
and Accessibility references. All JS operations, including keys and AX edits,
require the observed window frame to stay current.

**Menu commands.** Socket clients that find `mac.menu.v1` in
`health.capabilities` can list and press the commands of an app's menu bar.
The MCP tools and the JavaScript package do not offer this.

- `mac_menu` takes `context`, `window` and `snapshot_id` from the session's
  newest observation. It reads the menu bar through Accessibility without
  opening a menu, sending input or changing focus. Each command has its `path`
  of titles, `enabled`, and any `mark` and `shortcut`. The Apple menu is left
  out, because its commands belong to the system.
- `focused: false` means that the window did not have the keyboard. Enabled
  states and marks can then describe another window of the app.
  `complete: false` means that the app did not answer in time for every menu.
- The `press_menu` operation of `mac_action` takes the `menu_id` and the
  position of a listed command. It follows the same action fence as other input
  and brings the window to the front first, because menu commands act on the
  focused window. A `background_only` press is refused.
- Before it presses, the service checks that the item still has the listed
  titles and mark and is enabled. If a title or mark changed, as with a command
  that switches something on or off, it returns `SnapshotStale` and presses
  nothing. List the commands again.
- Secure input, a held modifier key or a protected field with the keyboard
  refuses the press, as it does for keys.

The reply means that the app accepted the command. An app runs it a little
later: TextEdit took 220 to 620 ms. A command that opens a dialog does not hold
the reply back. Observe again to see the effect.

An editor can expose its primary range while hiding additional selections.
The observation still shows that primary range when the editor lacks
`AXSelectedTextRanges`. JavaScript `select_text` requires exactly one range
in that list matching `AXSelectedTextRange` at observation, before the write
and during verification. Losing that evidence after the write returns
`SKY_CUA_ACTION_OUTCOME_UNKNOWN`. Observe again before deciding what to do.

Safari does not have `AXSelectedTextRanges`. A page has one selection at most,
so a web editor offers `select_text` without that list. A browser can also
count a range differently from the text it reports: Chromium leaves out the
breaks between paragraphs of rich text, then reads back the range it was given.
For a web editor, the selected words must match the words at that range.
Otherwise the observation shows no selection and `select_text` is withheld. An
insertion point selects no words, so it cannot be checked this way.

An abort before dispatch prevents input. After dispatch, cancellation can
interrupt a sequence between complete key pairs or release a drag early.
Cancelling an installed REPL cell terminates its kernel. The daemon watches
the kernel's socket for EOF and keeps the desktop lane through input cleanup.
An explicit abort leaves the client waiting for the original reply before
reusing the turn. During multi-part typing, the service checks the observed
window, dialog and key recipient before each subsequent part and stops if
any check fails. An uncertain result requires a new observation before deciding whether
anything remains to do. The client never replays input after a socket write.

**Action fence.** The service accepts a state-changing action only for a
present, fresh AppShot whose snapshot is the latest. On macOS it then
requires the AppShot's window to still resolve by its exact `CGWindowID`,
and the snapshot the action is built from to name that window; it does not
require the window to be focused. The backend declares
`ActionTargeting::RequestWindow`,
because every action is addressed to the window of its own snapshot or
fails. That is checked when the action is dispatched; see the known
limitations for keyboard input whose key window changes while it is being
typed. An agent can therefore observe and act on a window while another
application stays in front.

An element's action point is the centre of the part of it that is visible in
the capture. AX reports a scrolled view's full document frame, so the raw
centre can lie far outside the window; an element with no visible part is
rejected with `InvalidRequest` instead of acting on whatever is at that
point. A scroll that names neither an element nor a point uses the current
pointer position. For a window target, the backend samples the pointer once
and checks that position against the window and any attached dialog before
posting the wheel at the same point.

For an observed editor, JavaScript and MCP refuse `set_value` when the
editor is protected or protection cannot be verified. JavaScript requires
the observation to offer the action. MCP can fall back to typing when a
verified editor lacks a writable AXValue. A failed or timed-out protection
check never triggers typing. After writing text, the service checks the
same editor for the requested value. It repeats only the read while the old
value remains visible. If protection changes after a focus request or the
write cannot be confirmed, the service reports an unknown outcome. Observe
again before deciding what to do.

The physical `set_value` fallback clicks its target first, so the select-all and
typing that follow replace that element's content and not the content of
whatever control already held key focus. When the request names an element,
the fallback runs only if that element is a text field, text area, combo
box, or search field that is not flagged `readonly` (it reports editable
text, or carries text readback): on any other element the click would be the
control's own action or take no key focus, so the request fails with
`ActionUnsupportedForEnvironment`. A named element that reports no bounds is
an `InvalidRequest`, for `set_value` and for a scroll, unless the request
also gives `x` and `y`, which are then the action point. A request that names
no element is typed at the given point or the current focus. An
empty value deletes the selected content.

The fallback reads the field's character count and selection before
Select All, then waits for the field to show all of its text selected before
it types anything. That selection is the baseline. A field that exposes no
readable count and selection is refused before Select All. If Select All does
not take effect within the edit wait, no replacement is typed and the call
returns `CuaActionOutcomeUnknown`. After the last event, which can be the last
segment of a multiline value or the Backspace for an empty one, the field
must show the replacement's UTF-16 length with the caret after it. Otherwise
the call returns `CuaActionOutcomeUnknown` and resends nothing. A multiline
value still proves each edit through its last Return or Tab, and only the
final count follows. A matching count and caret cannot detect different
characters of the same length. If a focus click was sent before a refusal,
the call reports an unknown outcome.

For `press_key`, `a` means the US A key position. On French AZERTY it produces
**q**. Use `char:a` to press the unmodified key that produces **a** on the
current layout. This requires a unique, direct mapping. Dead keys and
multi-character translations are refused. Use `type_text` for literal Unicode,
including composed and non-Latin text. Command and Control letter shortcuts
keep their original positions. A conflicting layout or enabled system
shortcut can prevent dispatch. See the [native input measurements](../research/2026-12-macos-native-timing.md).

Physical typing goes through the system text-input path, so application
features such as automatic capitalisation and autocorrection apply to it.
Ordinary `type_text` and physical `set_value` requests now allow at most
1,000 key events even without a named window, down from 6,250 for that
case. Each line break, tab or run of up to 20 UTF-16 units counts as one
event. Split longer text into smaller requests. An oversized request returns
`InvalidRequest` before the fallback can focus, click or type. Direct
Accessibility value writes do not use this limit. JavaScript turns retain
their own deadline and the 6,250-event ceiling.

Keyboard dispatch checks secure input, held modifiers and the focused
Accessibility element. Each later segment must still reach the initial
recipient, including when no window was named. A named window and its
dialog must still own that recipient on the chosen route. A failed
check after the first write stops typing with
`CuaActionOutcomeUnknown`. Some input may already have reached the app. Observe again
before continuing. The backend does not refocus the window, switch routes or
retry the text. An ordinary call also stops this way after 45 s, before its
client stops waiting. The recipient check applies to ordinary
desktop MCP calls, JavaScript actions and the `set_value` fallback.

For plain `type_text` in an observed, writable native `AXTextField` with
a readable caret and no selected text, the service checks the character
count and caret after the last event. For ordinary Unicode text, Sky can
address the foreground app directly from the first key pair if Accessibility
confirms the field and the window belong to the same process. It still
requires that process in front before every pair. A field hosted by another
process, a missing process ID, control characters, and physical replacements
keep their original routes.

The readback excludes any selected autocomplete
suggestion at the caret and waits up to 160 ms for a delayed edit, including
when only a prefix has appeared. An absent, partial or
unexpected edit returns `CuaActionOutcomeUnknown`. Input is never repeated.
An app that rewrites the text can also trigger this stop. Matching counts do
not prove the characters themselves, so the call grants no verified effect.
Other recipients and selections keep the ordinary
posting behavior. Observe the result before continuing.

A line break posts Return, and a tab posts Tab. Either can change the key
window or move focus. When more text follows, Sky also checks the edits
through that key before sending the rest. The same editor must report a
single selection, the expected text length and caret in UTF-16 units, and
the exact new characters in the inserted range. Only the inserted range is
read. Without a readable single selection, Sky refuses before typing a
prefix. This can include a standard one-line text field that reports a
caret but cannot rule out another selection. Send a navigation key as
a separate action and observe the next recipient before typing into it.
For a physical replacement, Sky also waits for Select All to cover
the original text before typing, and confirms the final segment after the last
event as described above. If the editor cannot show an edit, rewrites it or
handles the key as a command, typing can stop after a partial write. Extra
readbacks count toward the deadline. For `type_text`, a final Return or Tab has
no suffix to withhold, so success still means the last event was posted and
does not guarantee delivery.

Both `press_key` and `type_text` require the focused element to report
protection as false or the protection attribute as unsupported. An empty
value can therefore prevent input even in an ordinary web field. See the
[WebKit controls](../research/2026-12-macos-native-timing.md#webkit-editor-coverage).

### Permissions and signing

On Apple Silicon, the installed client opens the exact
`Sky CUA Service.app` in its runtime through Launch Services. The service
owns the socket. Both the MCP client and operator CLI ask the serving process
for its permission state, including when a second client reuses it. The
`sky-cua-service doctor` and setup launchers also route through this client.
A source build or an override pointing at a bare executable still uses the
launching application’s grants. Avoid running the binary inside the app by
hand. If a separate development daemon has the socket, quit it or give the
two installations different `SKY_CUA_SERVICE_SOCKET_PATH` values. A symlink
to the installed executable works. A separate copy, including one running
from a [randomized Gatekeeper path](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution),
cannot be verified as the installed daemon. Quit it and use the installer.

1. Run `sky-cua-client doctor`. It checks Accessibility, Screen Recording and
   event posting separately without asking for access. A successful health
   check only establishes that the service responds.
2. Run `sky-cua-client setup-accessibility` or call `setup_desktop` with
   operation `accessibility` to request the missing permissions. In System
   Settings → Privacy & Security, check **Sky CUA Service** under **Device
   Control and Data Access** (Accessibility on earlier versions) and **Screen
   & System Audio Recording**. Event posting has a separate preflight but
   shares the device control pane. Setup reports the effective checks before
   and after requesting access. A successful request can still leave checks off.
3. After **any** permission change, quit `sky-cua-service` in Activity
   Monitor. Run doctor again to start the service and verify all three checks.
   The running process can retain its previous answers after both grants and
   revocations, even when macOS offers no restart prompt. To restore access,
   run setup and enable only the desired grants, then repeat this step.

The default build signs the service ad hoc with the identifier
`com.heliasar.sky-cua.service.local`. Its
[designated requirement](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements/)
depends on the build hash. A new build may require fresh consent even with
the same display name. If a switch is on but doctor still reports missing
access after restart, remove only the stale **Sky CUA Service** row in that
pane with **−**. Run setup again. If the row does not return, click **+**,
press Shift-Command-G and select the installed app. The default path is
`~/.local/share/sky-cua/bin/runtimes/darwin-arm64/Sky CUA Service.app`.
Enable the switch, restart the service and check doctor again. Leave other
apps and permissions alone. If a normal quit times out, check the running
process before retrying. A doctor response from the same process does not
confirm a restart. After a restart discard old observations, capture the
target again and check the effect of one action before continuing.

For a persistent signed build (so macOS TCC grants survive unattended
upgrades), build on macOS with a valid **Developer ID Application**
certificate (preferred) or **Apple Development** certificate in the keychain.
When `SKY_CUA_MACOS_SIGNING_IDENTITY` is unset, the build discovers an
unambiguous Developer ID Application certificate first, then Apple
Development, and falls back to ad hoc (`.local`) only when neither is
present. If multiple certificates exist in the chosen tier, the build fails
closed rather than guessing; set `SKY_CUA_MACOS_SIGNING_IDENTITY` to the
40-character certificate SHA-1 fingerprint (or `-` to force an ad hoc
`.local` build). Set `SKY_CUA_MACOS_SIGNING_KEYCHAIN` to target a specific
keychain and `SKY_CUA_MACOS_SIGNING_TEAM` to pin a 10-character Apple Team
ID during verification.

Persistent signed builds use the bundle identifier
`com.heliasar.sky-cua.service`, Hardened Runtime (`--options
runtime`), a secure timestamp (`--timestamp`), and an Apple-anchored
designated requirement (no `cdhash`). Both the installer and the runtime
client verify the static bundle signature and enforce identity continuity:
an in-place upgrade refuses to downgrade a signed installation to ad hoc
`.local` or replace it with a different designated requirement unless
`SKY_CUA_ALLOW_SIGNING_IDENTITY_CHANGE=1` is set explicitly. The client
also verifies the live socket peer's dynamic code signature against the
installed app's designated requirement via `Security.framework` before
sending requests. The installer never signs on the user’s behalf, and this
does not notarize the archive.

To check attribution independently, run `just verify-macos-smokes packaging`
before granting access in a disposable guest. The smoke matches the socket
peer to the installed executable and the responsible process in
[macOS privacy logs](https://support.apple.com/guide/deployment/privacy-preferences-policy-control-payload-dep38df53c2a/web).
Reinstalling identical bytes tests daemon replacement. The packaging check
also pauses its private peer, queues a connection and one normal quit, and
requires both process exit and socket release after resuming it.

Run `cua-denied`, `cua-screen-only` and `cua` with the corresponding effective
grants in that guest. Keep the first run's `permissions.jsonl` and
`shutdown.jsonl` even on failure. The timestamps share a monotonic clock.
Counts list the sibling first and the target second. The recorded owner
identifies who was frontmost at a checkpoint. Only
separate observation can establish what a prompt said. Leave prompts for
the operator. To verify the failure path, run
`MACOS_QA_SUITE=cua-screen-only ~/.agents/skills/sky-box/scripts/sky-box test -- cua-screen-only --steal-focus`
with capture alone enabled. The controlled cover must fail the foreground
assertion and both counters must remain zero.

To test grant continuity, repeat with two different builds signed for
distribution, compare `codesign -dr -` and `codesign -dv --verbose=4` on each app, and record doctor
before and after restart, upgrade, revocation and explicit re-grant.

**Daemon lifecycle.** The client verifies the socket peer's process id and
start time before it will signal a daemon, and only a freshly verified
process generation is ever signalled. On macOS the client also treats a
daemon as stale when the service binary's modification time is later than the
daemon's start, and replaces it, so a rebuilt binary takes over on the next
client launch without manual cleanup. The inode change time is not used
because cargo re-clones an unchanged binary on invocations that do not
relink, which would restart a daemon serving live sessions. An install that
preserves a modification time older than the running daemon's start is
therefore not detected; an installer must restart the daemon itself. A
modification time in the future is ignored until the clock passes it, because
it would mark every replacement daemon stale as well. The daemon exits after
300 s idle.

## Source paths

- `crates/sky-cua-macos/src/backend.rs`, `backend/` — `MacosDesktopBackend`.
- `crates/sky-cua-ax/src/` — worker lanes, tree reads, vocabulary,
  semantic actions, retained element handles, Chromium wake-up.
- `crates/sky-cua-macos-core/src/windows.rs`, `windows/`, `displays.rs`,
  `window_match.rs`.
- `crates/sky-cua-macos/src/capture.rs`, `capture/`.
- `crates/sky-cua-macos-core/src/input.rs`, `input/`, `keymap.rs`, `keymap/`.
- `crates/sky-cua-macos-core/src/permissions.rs`, `permissions/`.
- `crates/sky-cua-macos-core/src/coords.rs`.
- `crates/sky-cua-service/src/backend_factory.rs` — backend selection.
- `crates/sky-cua-client/src/service_launcher.rs`,
  `crates/sky-cua-platform/src/process/darwin.rs` — peer identity, process
  generation, and rebuild staleness.
- `justfile` — `verify-rust` dispatches to `verify-rust-linux` or
  `verify-rust-macos`.

## Verification

- Pin a verified Darwin archive in `MACOS_QA_ARCHIVE`, set
  `MACOS_QA_SUITE=checked-effects` and run
  `sky-box test -- checked-effects --repetitions 10`. The first block
  is cold. Each later block pairs both installed callers with a legacy
  JS press and full-window polling on the same control. The synthetic
  app records callbacks separately from publication. In `checked.json`,
  `ax_trips` counts instrumented AX element requests through recognition
  or failure, excluding observer registration and local timeout settings.
  The panel and native pointer samples bracket actions. They do not
  measure display scanout.

- With the same pinned archive, set `MACOS_QA_SUITE=fast-actions` and run
  `sky-box test -- fast-actions --repetitions 10`. It drives the installed MCP
  client through actions that use only the returned observation, a refused
  window mismatch, the wait for a late change, and clicks with Sky's cursor
  drawn into the image, as on macOS 27. The synthetic apps' callback
  logs decide what was pressed. `timing.json` compares tool time for four
  presses with and without a separate look, without model turns.

- `just verify-rust` on macOS: `cargo fmt --check`, clippy with
  `-D warnings`, and `cargo nextest run` over every workspace member except
  `sky-cua-linux` and `sky-cua-cosmic-helper`.
- Exercise the installed REPL in one disposable Sky Box guest. Run
  `just verify-macos-smokes cua-denied` on a fresh install. With explicit
  approval, add only the exact installed Sky CUA Service app using the
  Screen Recording picker and run `just verify-macos-smokes cua-screen-only`.
  This checks image-only capture and denied keyboard input. A first-use
  recording prompt may interrupt the foreground assertion. Address it only
  for the approved app, then rerun the same check. Add the same
  bundle in the Accessibility picker with approval, then run
  `just verify-macos-smokes cua`. Each run restarts the service, checks the
  executable and grants, and uses the installed Node process. To reuse an
  identical archive for all three runs set `MACOS_QA_ARCHIVE` to its
  absolute path. This takes precedence over `MACOS_QA_CUA_ARCHIVE` and
  also covers the [two-server upgrade check](../../runtime/cua-node/README.md#disposable-mac-upgrade-check). A changed ad hoc binary needs a fresh grant check.
  The positive run checks a covered window and its sibling, physical
  fallback, AX readback, movement and service restart. It also checks
  explicit abort and actual MCP cancellation during a drag, cancellation of
  a queued key and a Return that redirects input to the other window.
  The installed MCP client and Node REPL use the same service for the
  typing checks. The fixture records ordinary multi-part text, keys
  deliberately ignored by a focused field, immediate and delayed focus
  changes on both key routes, and a sheet opened after the observation.
  It also checks a multiline insertion and a replacement where Select All
  takes effect after the first selection read.
  It samples the stack independently. A targeted click that raises its
  window must report `WindowOrderChanged` even if the foreground app and
  pointer stayed put. The fixture also verifies exact activation,
  frontmost capture, wheel delivery and text entry.
  Release the guest after the batch. Keep captures outside the checkout.
- [`just verify-macos-smokes gestures`](../research/2026-12-macos-gestures.md#reproduce)
  compares foreground and fully covered AppKit, Brave and Electron windows
  through the installed launcher and JavaScript client. It checks callbacks,
  strict `background_only` refusals for covered hover and native AppKit
  gestures, menu dismissal, changed frames, cancellation and button release.
- `just verify-macos-smokes cua-cancellation` runs the installed client and
  service under the guest fixture's permissions. It checks interruption of
  a drag, multi-part typing and a queued key by notification, client exit
  and loss of the response reader. It also checks independent clients,
  request ID reuse and a final call that closes stdin and waits for output.
- `just verify-macos-smokes menu` compares the app's own use of a control
  with an element press and a coordinate click, behind a second application.
  It checks independent callbacks, focus, the covering hit, the physical
  pointer and the window order until 4 s after the response.
- `just verify-macos-smokes appshot` checks the dedicated protocol in a
  guest with an authorized QA daemon. The same fixture ran separately
  against the installed service launched by the client on macOS 26.6.2.
  On a single display, the 545-point covered window yielded a 380-pixel
  image with the expected blue marker. One AX press reached the owner.
  Across 59 samples the cover stayed active, the sibling remained above
  the owner and the physical pointer stayed still. Opening a sheet then
  replaying the request returned `SnapshotStale` with no second press.
  Restarting with only Screen Recording allowed still returned the owner
  image by ID, with unavailable AX text. Frontmost selection was denied.
- Linux compile coverage of the shared changes: `cargo check --workspace
  --all-targets` in an arm64 Linux container with the packages
  `.github/workflows/rust.yml` installs.
- [Disposable guest probes and click results](../research/2026-12-macos-desktop-probes.md)
  cover the ten ignored `live_*` tests, a slow AX responder, activation
  under normal and floating windows, and desktop MCP clicks in Brave and
  Electron. Use the guest runner to supply the fixtures and keep live
  captures outside the checkout.
- Live proof, 2026-11-11, through `sky-cua-client mcp` against an isolated
  daemon and a scratch TextEdit document: `doctor`; window listing; `observe`
  with screenshot (about 160-200 ms on a debug build); `desktop_set_value`
  through AX; `desktop_keyboard` chord and text; `desktop_pointer` click at
  screenshot pixel coordinates, drag selection, and secondary click;
  `desktop_scroll` in both directions verified by scroll-bar position; an
  element-targeted click as an AX press; and `activate_window` in both
  directions. The daemon was replaced automatically across four rebuilds with
  one daemon running afterwards.
- Live check, 2026-11-13, same setup: a click addressed by snapshot pixels
  succeeds while the window is at its captured frame; after the window is
  dragged by its title bar the same snapshot's click fails with
  `SnapshotStale` and a fresh snapshot's click succeeds; `type_text` over
  the key-event limit is refused.
- Live check, 2026-11-14, same setup, with TextEdit in the background and
  another application frontmost throughout: `observe` of a TextEdit window
  reported `WindowCapturedInPlace`; `desktop_keyboard` `type_text`,
  `press_key` Shift+Left, and `press_key` Return each reported
  `ProcessTargetedInput` and changed the document as expected; the frontmost
  application and the window order did not change, and TextEdit's other
  windows were untouched. Typing into a TextEdit window that was not the
  application's key window reported `ProcessTargetedInputUnavailable`,
  brought the window to the front, and succeeded. Before the action fence
  followed `ActionTargeting`, the same sequence was rejected with
  `AppShotRequired` (`wrong_target`).
- Live check, 2026-11-14, same setup, with TextEdit and Calculator in the
  background and another application frontmost throughout: a
  `desktop_pointer` click at screenshot pixel coordinates placed the TextEdit
  caret on the targeted character, and one on Calculator's 7 key entered a
  single 7. Both reported `ProcessTargetedInput`; the frontmost application
  and the window order did not change.

- On 2026-12-12 in a disposable macOS 26.6.2 guest, the bare installed
  service inherited all three permissions from the guest agent. Two separate
  test hosts then ran the installed CLI and MCP client in both launch orders.
  Each pair shared one app process. The guest’s TCC log matched each service
  PID to preflight requests for Accessibility, ScreenCapture and PostEvent.
  Each request’s subject was `com.github.becksclair.sky-cua.service.local`.
  All three checks stayed false after restart and after installing another
  ad hoc build with a different code hash. The installer rejected modified
  app metadata and an ad hoc signature using the distribution identifier
  while the previous installation continued to answer both clients.

- In a fresh guest on the same macOS version, setup named **Sky CUA Service**
  in the consent UI. With both switches enabled, the installed MCP client
  captured a test window, found its button through Accessibility and clicked
  it. An independent window sample confirmed the counter changed from 0 to 1.
  The grants survived restart. An upgrade to a different ad hoc build lost
  all three grants despite both switches remaining on. Toggling alone failed.
  Removing the stale rows, granting access to the replacement app and
  restarting restored the click. Revoking Screen Recording alone blocked
  capture. Revoking Accessibility alone also removed event posting. Capture
  still worked, the AX tree was unavailable, and a click returned
  `PermissionRequired` with the counter unchanged. Each re-grant and restart
  restored the counter change. This exercise did not test a Developer ID
  upgrade.

- On 2026-12-19 in a disposable macOS 26.6.2 guest, two distinct
  `Apple Development`-signed standalone builds (different service SHA-256
  and CDHash, shared `com.github.becksclair.sky-cua.service` bundle ID,
  same Apple Team ID, and identical non-`cdhash` designated requirement)
  passed `packaging` and `upgrade-continuity` end to end. Pre-consent
  `doctor` attributed non-prompting preflights (`preflight=yes`) to
  `com.github.becksclair.sky-cua.service` and refused capture with
  `PermissionRequired` and zero fixture change. After granting Accessibility,
  Screen Recording and event posting to Build A, both CLI-first and
  MCP-first orders verified the actual service peer, all desktop doctor
  checks, a usable window screenshot, and exactly one fixture counter change
  (sibling unchanged). Performing a normal in-place upgrade from Build A to
  Build B without altering System Settings or TCC automatically replaced the
  running Build A daemon and preserved all three effective grants across
  restart and both client orders (usable screenshot and one fixture change
  each). The installer rejected an ad hoc `.local` downgrade, an ad hoc
  signature claiming the persistent bundle ID, and a System-keychain-trusted
  foreign self-signed certificate while leaving Build B intact; the runtime
  client rejected both a tampered bundle launch and a foreign socket peer
  with zero bytes sent. Revoking Screen Recording alone blocked capture with
  truthful non-prompting diagnostics; revoking Accessibility/event posting
  alone kept capture working while denying input (`PermissionRequired`,
  counter unchanged); each re-grant and restart restored the verified action.
  Same-team Developer ID Application continuity follows the same
  Apple-anchored designated-requirement path but has not yet been tested
  with a Developer ID certificate.

An isolated daemon for testing uses a private `HOME` and XDG directories and
a short `SKY_CUA_SERVICE_SOCKET_PATH`, because an absolute path under a
deep directory exceeds the 104-byte Unix socket path limit. Swap a rebuilt
service binary into place with a rename, not an in-place overwrite.

## Known limitations

- Session presence can prevent idle display or system sleep. It cannot
  read the lock state, unlock a session or relock it.
- [`desktop_launch_app`](macos-app-launch.md) is off by default. It accepts
  one installed bundle identifier. Apps can activate themselves.
- [Window actions](../../packages/sky-cua-js/README.md#macos) require a
  fresh observation. [OpenCode Browse](opencode-browse.md) controls a
  paired Chromium profile separately.
- The [agent cursor](agent-cursor-overlay.md#macos-panel-host) cannot hide
  the system pointer. On macOS before 27 the service hides the overlay for
  its own captures. Other applications can still record it.
- [Dialog capture](../research/2026-12-macos-dialogs.md) requires the
  owner and each attachment to intersect the selected display. Ambiguous
  ownership withholds attachment pixels and controls. If ownership is
  known but focus cannot distinguish the attachments, the capture is
  still available and the owner refuses input.
- `activate_window` reports success with a `WindowFocusUnverified`
  diagnostic when macOS accepts the request but the window does not become
  focused.
- Secondary clicks and drags outside supported inactive documents can
  require foreground input. Scrolling, pointer moves, the `set_value`
  fallback and foreground-only chords can also move the real
  pointer or bring the target forward. Window-addressed scroll events had
  no effect in the [original experiment](../research/2026-11-macos-per-window-targeting.md).
- Except for the editor readbacks above, process-targeted input is confirmed by transport only. An application
  that ignores posted events while inactive reports success and shows no
  change; observe again to verify.
- Process-targeted clicks rely on a private symbol and undocumented event
  fields. The order diagnostic misses a change that reverts between samples
  or comes after 2 s. The system-wide hit check and HID delivery are also separate
  operations. A window that moves between them can change the recipient.
- While a primed click is delivered, the target application briefly
  believes it is active. The "deactivated" event that follows can close a
  menu the click opened. A custom menu opener can look like an ordinary
  button to Accessibility. An element press sends no such event.
- The MCP `desktop_pointer` tool exposes no click count, so a multiple
  click is reachable only through the service's action request.
- Window-scoped typing rechecks the key window between parts. A focus
  change after a check and before the application handles the posted key can
  still redirect that key. Without a named window, Sky rechecks the
  original focused element and process between parts too.
- `expand` and `collapse` are advertised from an element's reported state,
  without probing whether its expansion attribute is settable (one more
  round trip per element on every read). An element that reports a state
  but offers neither a settable attribute nor a press fallback fails the
  action with `ActionRequiresPhysicalInput`.
- Brave covered since its first window can withhold its page, or only its
  press actions, even after activation. Observation reports the gap and
  never uncovers the window. Electron woke under the same cover. See the
  [cold-start results](../research/2026-12-macos-desktop-probes.md#windows-covered-since-creation).
- Multiple displays, mixed display scale factors and same-team Developer ID
  Application upgrades (once a Developer ID certificate is enrolled) remain
  unverified; same-identity Apple Development A→B upgrade continuity is
  verified above. A changed ad hoc build can require a fresh grant even if
  System Settings shows both switches on.
- Bare development daemons retain the first launching host’s permissions.
  Installed builds use the app launch path described above.
- Rebuild staleness is not detected when `SKY_CUA_SERVICE_PATH` points at a
  wrapper script, because the modification time read is the wrapper's.
- A daemon is identified by the executable name `sky-cua-service`, as on
  Linux. A daemon running from a binary with another name is never judged
  stale by a rebuild and the client refuses to signal it, so replacing it is
  manual.
- [Hosted macOS CI](../../.github/workflows/rust.yml) runs Rust checks.
  The interactive suites require a Sky Box guest.

## Related

- ROADMAP: "Phase: macOS parity".
- [`windows-uia-automation.md`](windows-uia-automation.md) — the backend this
  one mirrors for contract vocabulary.
- [`agent-cursor-overlay.md`](agent-cursor-overlay.md) — the visible agent
  cursor, including the macOS panel host.
- [`service-desktop-request-lane.md`](service-desktop-request-lane.md) —
  server-side request deadlines.
