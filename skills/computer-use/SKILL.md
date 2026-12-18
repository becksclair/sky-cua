---
name: computer-use
description: "Use sky-cua desktop tools for native apps, windows, OS dialogs, and physical browser-chrome UI on macOS, Linux or Windows. Do not use for browser page content or tasks explicitly using browser_input, observe(surface=browser), browser screenshots/CSS coordinates, or phone/Android control."
---

# Computer Use

For browser page content or explicit sky-cua browser-surface requests, use the
browser surface when it is enabled and advertised; otherwise report that the task
requires a disabled surface. Browser CSS pixels and desktop screenshot pixels are
unrelated; never reuse coordinates between them.

Load `references/platform-linux.md` only for Linux, KDE/KWin, XWayland, or native Wayland behavior.

On Apple Silicon Macs, run `doctor` to check Sky CUA Service permissions.
Screen Recording controls images. Accessibility controls the tree and input.
Choose a specific window by exact PID and window ID with
`observe(surface="desktop")`. For named controls, prefer `desktop_action`:
- **2 to 4 known visible reversible buttons in one call:** pass
  `operation="press"` with exact `pid`, `window_id`, `appshot_id`,
  `snapshot_id`, `reversible=true`, and
  `steps=[{"element_index": ...}, ...]` (for example a keypad code or
  filter/item buttons). You do not need to predict each `effect`—control-only
  steps re-find each later button by role, name, and hierarchy, stop if a press
  changes nothing visible or a later control disappears, duplicates, disables,
  or hides, and report `changed` (never `verified`). You may also add an
  optional `effect` (`window_title`, `value`, or `selected`) on any step to
  require `verified`. Never include approvals, submission, deletion, purchases,
  or controls not yet seen.
- **Single control (or when the next control is not known yet or not
  reversible):** use `operation="press"` by `element_index` and an expected
  `effect` (`window_title`, `value`, or `selected`) to verify in one call, or
  use `operation="activate"` / `operation="perform_action"` when no supported
  effect is declared.
Reserve `desktop_pointer` image pixels for
canvases, unlabeled controls, partial trees, secondary clicks, and drags.
State-changing macOS MCP actions return fresh `appshot_id`, `snapshot_id`, and
what changed in the controls by default (with an image only when controls cannot
explain the result; pass `include_observation=false` to opt out), so a separate
`observe` after each action is not needed unless the update is unavailable, the
window closed, another window opened, or the app updates more than about a
second later. An accepted input alone never proves the intended result:
post-action updates and control-only `press` steps report `changed` or
`unchanged`, and only a declared expected `effect` receipt reports `verified`. If using the installed Node REPL, start the service
through the desktop client first and use
`const {sky} = await import('@heliasar/sky-cua')` with a fresh
`sky.get_app_state` observation (JavaScript actions return outcomes only).
For repeated fast interactions in one macOS window without per-step screenshots,
open an interruptible operator session (`desktop_operator_session` in MCP, or
`sky.openOperatorSession({ target })` in JS):
- **Named multi-step plan without per-step images:** call `open` (default `full`
  mode grants immediate authority and arms local takeover: Escape stops, user
  activity pauses), inspect the compact control map and `basis`/`snapshot_id`,
  and `propose` one checked `press` or a 2–4 step `sequence` at that exact
  `basis`. Never split or silently replay a failed plan; inspect `propose.verified`
  and `propose.skipped`, then `poll` for a fresh `basis`.
- **Read-only inspection:** open with `mode: "read_only"` (or call
  `sky.compactMap({ target })`) when you only need current controls without
  mutation authority or reserving the window.
- **Pause/resume & visual fallback:** after user activity pauses a session, call
  `resume` (default 300 ms quiet-input settle window) to re-observe before
  planning again. When controls cannot explain a canvas or unlabeled target,
  fall back to `observe(surface="desktop")` + `desktop_pointer`. Always `close`
  the operator session when finished so the window and takeover tap are released.
- **Guide-only pointing & pending-decision feedback (macOS):** use
  `desktop_guidance` in MCP or `sky.openGuidance()` in JS to highlight controls,
  draw arrows/labels, or show a `pending_decision` target mark while approval is
  pending — without stealing focus, blocking input, or authorizing any click.
  Always clear with `resolve_decision` / `close`; pending-decision marks are
  feedback only and never evidence that an action ran.
Report missing access before continuing.

## Mandatory plan fields

- After discovery or target activation, call `observe(surface="desktop")` and retain its exact `appshot_id`. Pass it on every state-changing desktop call; `snapshot_id` does not replace it. `AppShotRequired` means no side effect ran. Inspect the returned recovery AppShot before continuing: if the target or state changed, reconsider the action instead of blindly retrying.
- **The cropped-pixel action contract is** `desktop_pointer(operation="click", appshot_id=<current AppShot id>, x=<crop-local x>, y=<crop-local y>, snapshot_id=<exact targeted-capture snapshot_id>)`. Never calculate, map, scale, or translate crop-local coordinates into desktop coordinates; authoritative geometry is enforced by the producing `snapshot_id`.
- For a requested state change, record the initial structured value, perform the action once, obtain a fresh structured readback, and require both the requested final value and `final_value != initial_value`. For Save, record the initial unsaved/saved indicator and require a fresh changed saved indicator. For Toggle, require the fresh structured final switch state to differ from the recorded initial state. Missing, ambiguous, or unchanged readback is failed/unverified; do not repeat the action speculatively.

## Tool Surface

- Use only sky-cua desktop tools advertised by `tools/list`: discovery, observation, doctor/status, desktop capture, setup/session presence, window activation, semantic actions, pointer, keyboard, scroll, toggle, and value setting.
- `desktop_pointer` is the click/secondary-click/drag tool, and `desktop_keyboard` is the type/key tool. The desktop surface has no move-only operation.
- There is no separate input grant to unlock.
- Never call `request_access` or substitute another built-in computer-use server.
- If desktop action tools are missing from `tools/list`, the sky-cua MCP connection is stale.
- Reconnect or restart a stale connection instead of falling back to a different server.
- Read successful grouped payloads under `structuredContent.result`.
- Read validation failures under `structuredContent.error`.
- Delegated branch failures keep their branch payload under `structuredContent.result` and set `isError=true`.

## Coordinates and Capture

- `observe(surface="desktop")` returns a canonical AppShot with the exact window image, semantic projection, action `snapshot_id`, and `appshot_id`; `capture_desktop` returns `snapshot_id` only.
- With capture metadata, x/y plus that `snapshot_id` are pixels in that snapshot.
- Structure-only snapshot ids scope element lookups but cannot translate screenshot pixels.
- Without `snapshot_id`, x/y are live screen coordinates.
- `capture_desktop` captures exactly one screen or one window crop.
- With no selector, `capture_desktop` captures the main display only.
- There is no whole-desktop, all-display, or virtual-desktop fallback.
- Identify the target window first and capture it by window selector or its specific display.
- Do not assume the app is on the primary monitor; use returned window display metadata when known.
- Pass the `snapshot_id` from the exact observation or capture that produced the image used for pixel action, especially for cropped windows, non-primary displays, scaling, or negative origins.
- For a cropped-window pixel action, pass the crop-local x/y with that exact `snapshot_id`; never translate the crop coordinate to a guessed absolute desktop point.
- Targeted crops can self-heal missing portal stream position from display topology.
- If `CaptureSourceGeometryMissing` or "targeted screenshot requires capture source geometry" persists, refresh window/display state with observe or doctor and retry that same targeted capture once.
- Widening capture scope cannot escape a targeted-capture geometry error.
- Pixel coordinates expire after visible transitions such as menus, popovers, renames, submenus, resizes, or display changes.
- Re-observe or re-capture before continuing after a visible transition.

## State

- Use session-presence status for lock/hold/unlock state.
- Use desktop resources for apps, windows, and focus.
- Use desktop observe for structure.
- Use `capture_desktop` for visual state and pixel targets.
- Run `doctor` before the first action when desktop access, capture, input, or session presence may be unavailable.
- Presence is opt-in via `SKY_CUA_PRESENCE_ENABLED`; unsupported errors mean it is not armed.
- Use window resources for exact `window_id`, focus, bounds, display, and terminal metadata.
- Use focused-window state only when current focus is the intended target.
- `observe(surface="desktop")` returns diagnostics, element anchors, text/value readback, and an optional focused-app screenshot.
- Use element query/offset/limit on dense trees when compact detail is insufficient.
- When an observation includes capture metadata, inspect `capture.inspection_image_path` first.
- Other capture paths are source/debug artifacts.
- The accessibility tree is structure, not truth.
- Fallback trees have real window bounds but blunt roles; treat them as visual anchors.
- When tree and screenshot disagree, the screenshot wins.
- Check `doctor.display_topology` before judging display-targeted screenshots.
- `display_count=0` or `DisplayTopologyUnavailable` means targeted display geometry is not authoritative yet.
- Prefer window targets plus returned snapshot ids over raw display clicks when topology is fallback or inferred.

## Actions

- Keep operation names, selectors, coordinates, text, keys, `appshot_id`, and `snapshot_id` as top-level tool fields.
- Treat `snapshot_id` as only the opaque id string; never pack JSON or action fields into it.
- Observe first and pass a concrete target from that observation.
- Reference the current snapshot/element for semantic actions, toggles, scrolls, and value setting.
- Prefer primitives advertised by `semantic_actions`: focus/select/expand/collapse, toggles, activate/custom actions, and numeric value setting.
- When the required semantic control is advertised, use it before keyboard or pointer input; keyboard convenience is not a reason to bypass a proven semantic control.
- Semantic affordances track current element state.
- If a semantic op is not advertised and returns `ActionRequiresPhysicalInput`, use pointer input.
- Use physical click/drag/scroll for sliders without a value interface, canvases, splitters, drag-and-drop, custom-painted widgets, and anything visible but unclear in the tree.
- A drag starts only when its start coordinate lands on the draggable handle itself: slider thumb, scrollbar grip, or drag source, not the surrounding track.
- macOS uses fixed drag pacing and ignores `duration_ms`. On backends with adjustable timing, try 400-800 ms for sliders and drag-and-drop.
- In background-only mode, primary clicks, secondary clicks and drags refuse before input across AppKit, Brave, Electron and WebKit windows. Keep the restriction when reporting the refusal. A visible checkbox or a successful ordinary click does not establish a safe covered action.
- To avoid foreground delivery on macOS, pass `background_only: true` at the top level of each desktop MCP action or Darwin JS action. Omitted or false permits ordinary fallback. Dispatched strict actions require `mac.background_only.v1` on the dispatch connection; locally gated calls (MCP checked press/steps, MCP/JS `drag_between`) return `SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` before transport. For an inactive app, use `desktop_set_value` (JS `set_value`) on a writable numeric slider (verified on AppKit; AX value readback) or `desktop_scroll` up/down on an observed AppKit pane by index (JS `scroll` at pixels inside one pane). AppKit scrolling requires one measurable document and a writable vertical scroll bar and checks both for movement. In Brave or Electron use vertical scroll on a fully visible, named region with a single column of aligned text rows in one document (>1.5 points clearance on all sides from page and container edges; target its index or a point near the start of text within every row’s width), where Sky reveals a clipped row through `AXScrollToVisible` and checks sampled visible-row movement. Verify app effects separately, since a control can expose an AX value that differs from its visible state. Use `desktop_keyboard` with `operation: "press_key"` (JS `press_key`) in an existing inactive key window's focused, nonsecure unprotected AppKit text area. Background-only shortcuts and typing require the editor to report a list of exactly one selection matching its current range. Standard enabled Command+A, Command+Up (from a caret or selection) and Command+Down (caret only) set a verified selection. Control+A posts a process key pair for a first-line caret without a menu binding. In the same writable editor, use `type_text` for short plain text (up to 12 segments of 20 UTF-16 units) or `press_key` for one unmodified lowercase ASCII letter on a matching layout. On interruption, inspect for a partial insertion. Other routes, including activation, indexed AX actions, checked presses, and pointer gestures, return `SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE` before input. Never downgrade or replay. Reobserve on stale (`SnapshotStale`) or unknown outcomes (`CuaActionOutcomeUnknown` on MCP, `SKY_CUA_ACTION_OUTCOME_UNKNOWN` on JS). Applications can raise their own windows. Sky samples for two seconds and reports detected raises as `WindowOrderChanged` on this or a subsequent action or capture. It never restores focus.
- Both ordinary and background-only macOS keyboard actions refuse input when Sky cannot verify that the recipient is unprotected (including `AXSecureTextField` password inputs, protected AppKit editors, or an unverifiable `AXContainsProtectedContent` flag). Ordinary foreground WebKit/Safari text controls work when `AXUIElementCopyAttributeNames` cleanly omits `AXContainsProtectedContent` and the subrole is not `AXSecureTextField`; observation distinguishes `protection_unknown` from `password` (both suppress text content). Do not switch input methods to bypass a protection refusal.
- In ordinary mode on macOS, hover, secondary clicks and drags can raise a covered window and move the pointer. Only a verified target in an inactive Chromium or Electron document supports a secondary click or drag under cover in ordinary mode.
- Observe the result after a gesture. A posted event cannot confirm a hover, menu or drop. Never replay a gesture with an unknown outcome.
- Use semantic value setting for text fields only with a proven semantic write path and readback.
- Otherwise click to focus, select all with `Cmd+A` or `Ctrl+A` as appropriate, type, and verify with a fresh snapshot.
- In a native file chooser, use focus/select for a file entry and activate Open/Choose separately. If only activate is available and it commits/closes the chooser, treat that activation as the commit and proceed directly to fresh closure/page verification rather than attempting a second commit.
- Do not pre-call activate-window before targeted desktop capture.
- Targeted capture already activates and focus-verifies on backends that act on the focused window; macOS captures the window where it is and brings it forward only for input that needs it.
- Use activate-window only when focus is needed without a fresh image.

## Completion

- Finish with success only when a fresh observation, capture, or readback proves the requested final state.
- Desktop evidence may verify native permission chrome and file choosers, but browser page content and upload results must be verified on the browser surface; if that surface is unavailable, stop unverified rather than substituting a desktop screenshot.
- For a toggle or other requested state change, compare the fresh readback with the initial state and require the requested final value; an unchanged readback is not success.
- Do not treat a request, a pre-action screenshot, stale coordinates, or a prose diagnostic as completion evidence.
- Treat `structuredContent.error` or `isError=true` as action failure, not success.
- Report failure when no documented fallback or fresh readback can establish the requested state.

## App Guidance

For app-specific behavior, check the snapshot's `app_guidance` field or load the matching file from `references/apps/index.json`.
