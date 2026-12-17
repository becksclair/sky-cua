# macOS Post-Action Observation and Fast-Path Guidance

## Summary

On macOS, state-changing desktop MCP tools now guide agents toward indexed
Accessibility controls first and return the next exact-window observation with
each action reply by default. Callers no longer need a separate
`observe(surface="desktop")` turn after every action on the same window.

Linux, Windows, browser, phone, and the `@heliasar/sky-cua` JavaScript facade
keep their existing contracts and replies.

## Tool Guidance (macOS Only)

When the MCP client advertises the macOS desktop surface:

- `desktop_action` recommends `operation="press"` with `reversible=true` and
  `steps=[{"element_index": ...}, ...]` (2 to 4 known visible reversible
  controls from one observation, with optional per-step `effect`), or single
  `operation="press"` by `element_index` with an expected `effect`
  (`window_title`, `value`, or `selected`) to verify one transition in one
  call. When pressing a single control without a supported expected effect, it
  directs agents to `operation="activate"` (which invokes `AXPress`) or
  `operation="perform_action"` for another named or indexed Accessibility
  action (such as `showmenu`, `pick`, `increment`, or `decrement`).
- `desktop_pointer` directs named controls to `desktop_action` and reserves
  image `x`/`y` coordinates for canvases, unlabeled controls, partial trees,
  secondary clicks, and drags (`drag_between` across two observed windows).
- All seven state-changing desktop tools (`desktop_action`, `desktop_pointer`,
  `desktop_keyboard`, `desktop_semantic`, `desktop_toggle`, `desktop_scroll`,
  and `desktop_set_value`) accept an optional boolean `include_observation`
  (default `true`). Pass `include_observation: false` to return only the
  action outcome.
- The element, scroll and pointer tools also accept the `pid` and `window_id`
  that the observation came from. They are a check, not a way to pick another
  window: if either one does not match the observation named by `appshot_id`,
  or this connection never saw that observation, the call is refused with
  `ObservationWindowMismatch` before any input.

## Post-Action Observation Behavior

The update runs in the MCP client over the existing service wire contract:

1. After a macOS action completes (or returns an uncertain outcome such as
   `CuaActionOutcomeUnknown` / `SKY_CUA_ACTION_OUTCOME_UNKNOWN`), the client
   requests a fresh AppShot of the same exact window (`frontmost: false`),
   keeping the same MCP session scope (`MacAppShot` with the session ID and
   exact PID + window ID when available).
2. The client compares the new AppShot against the cached baseline observation
   from this MCP connection and appends a bounded summary to both `content`
   (model-facing text) and `structuredContent.result.observation_update`:
   - Fresh `appshot_id` and `snapshot_id` usable directly in the next action.
   - Control differences (`added`, `removed`, `changed`) with current
     `element_index`, `role`, `name`, `value`, and `state`.
   - When unchanged controls shift to new indices, or the change is large, the
     reply sends a bounded compact list of current controls (up to 40 controls
     and a 12 KiB text cap) instead of a diff, and reports any omissions.
     Controls that are focused, new, changed or inside an open dialog, popover
     or menu are kept first. New and changed ones are marked.
   - Comparison uses the full visible text, so an edit past the point where the
     reply cuts a long value still counts as a change.
3. Images are attached only when the active model supports images and controls
   cannot explain the result:
   - Accessibility tree is unavailable, timed out, partial, or truncated.
   - Diagnostics or `observation.causes` indicate active disagreement, torn
     capture, unconfirmed effects, or attachment/window changes (routine
     preview-less `DesktopCaptureFenceUnavailable`, `FrameFenceUnavailable`,
     and `SemanticsUnconfirmed` alone do not force an image).
   - Image SHA-256 digest changed while controls and window title did not.
   - When neither controls nor pixels changed, the reply states that nothing
     visible changed and sends no image.
   - On macOS 27 and later Sky draws its own cursor into the image. The
     comparison uses the image from before that, so a moved cursor is neither a
     change nor a reason for an image.

## Authority, Safety, and Limits

- **Action outcome is authoritative.** If the post-action capture fails, times
  out, or the window closed, the completed action remains `isError: false`, is
  never repeated, and carries a short note asking the caller to call
  `observe(surface="desktop")`. An uncertain action remains `isError: true`
  even when the post-action observation succeeds.
- **Bounded wait for delayed updates.** After a completed action without a
  verified effect, if the first capture matches the original baseline, the
  client pauses briefly with growing delays (100, 200, and 400 ms; up to three
  extra captures within ~1 second) and compares each capture against the
  original baseline until the title or controls change. A pixel-only change
  gets one extra look and then returns what is known rather than waiting out
  the full limit. Checked presses (verified), uncertain outcomes, missing
  baselines, closed windows, and replaced windows capture at most once. The
  entire follow-up phase (all captures and pauses) stays within the five-second
  budget, giving each capture only the time that remains. If a later capture
  fails after an earlier one succeeded, the client reports the failure rather
  than returning earlier IDs that may no longer be valid. `observation_update`
  reports `waited_ms` and `captures`.
- **Window raises keep their name.** The service reports each
  `WindowOrderChanged` once, to the next action or capture, which is now often
  this update. A raise received by any of its captures is added to the action's
  `diagnostics` (inside `outcome` for a checked press) and to the text, even if
  a later capture replaces the one that received it, or fails.
- **No false verification.** Post-action updates and control-only `press` steps
  report `changed` or `unchanged` (or `observed` when no baseline was cached).
  Only a declared expected `effect` receipt (`effect.outcome`) reports
  `verified`.
- **No target guessing.** If the window closed or a different window is
  returned, the client never falls back to `frontmost: true`; it reports what
  happened and asks for a fresh observation.
- **Refusals before input.** Pre-input refusals (such as
  `SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`, `ActionRequiresPhysicalInput`,
  `SnapshotStale`, or `AppShotRequired`) do not trigger a second capture,
  keeping any valid snapshot intact.
- **Hidden text stays hidden.** Controls flagged as `password`, secure text
  roles, or `content_suppressed: true` have their values stripped before
  caching, comparison, and output.
- **Background-only stays passive.** The capture after a `background_only`
  action carries the same flag, so it neither requests nor extends automatic
  sleep prevention. A separate `observe` still does.
- **Cancellation and disconnect.** Cancelled or disconnected calls do not start
  a post-action capture and shut down in-flight post-action reads without
  delaying cleanup.
- **Late asynchronous updates.** Delayed UI changes that land within roughly a
  second of an unchecked action are picked up automatically by the bounded wait
  above. If an application updates even later, `observation_update` reports
  that nothing visible changed along with how long it waited; call
  `observe(surface="desktop")` when a slower update is expected.

## Direct Socket Compact Maps (`mac.compact_map.v1`)

Socket clients that do not use MCP or JavaScript can request a bounded,
read-only compact control map directly over the service NDJSON socket:

- **Negotiation:** Check `health.capabilities` for `mac.compact_map.v1` before
  sending `mac_compact_map`. Older or non-macOS daemons do not advertise the
  capability; `sky-cua-client` (`ServiceClient::mac_compact_map` and
  `sky-cua-client mac-compact-map`) verifies `health` on the connected socket
  first and fails closed with `SKY_CUA_CAPABILITY_MISSING` without sending the
  request.
- **Wire contract:** See
  [mac-compact-map-v1.json](../../crates/sky-cua-platform/tests/fixtures/mac-compact-map-v1.json).
  Callers supply `context` (`session_id`, `turn_id`, optional `deadline_ms`, no
  `appshot_id`), either an exact `target` (`{pid, window_id}`) or
  `frontmost: true`, and optional `options` (`base_revision`, `max_elements`,
  `max_response_bytes`, `focus_id`, `target_id`, `pruning`). Omitting
  `base_revision` always returns a full `reset` map; supplying the previously
  applied revision enables incremental `delta` updates when valid.
- **Read-only boundary:** `mac_compact_map` never publishes an AppShot, never
  evicts retained action handles, never holds session presence, and never
  grants action authority.
- **Overlay layer prioritization and tagging:** Real macOS AppKit pop-up menus
  (`NSPopUpButton` -> `AXMenu`) and context menus (`NSMenu.popUp` -> `AXMenu`)
  appear inside `AXWindow`'s Accessibility tree while open, whereas closed
  menus and the permanent application `AXMenuBar` do not. When trimming to
  `max_elements`, visible controls in an open menu are ranked alongside active
  dialogs and popovers (with the topmost/innermost active overlay ranked first,
  ignoring permanent `menu_bar` and closed menus). Every projected control
  carries an explicit `layer` (`window`, `dialog`, `popover`, or `menu`), and
  maps expose `active_menus` and `surface_signals.has_active_menu`.

## Multi-Step Presses (`steps`)

On macOS, `desktop_action(operation="press")` accepts either a single
`element_index` + `effect` or `steps`: an ordered array of 2 to 4 objects
referencing the single observation named by `appshot_id` and `snapshot_id`.
Each step requires `element_index` and may omit `effect` (control-only) or
declare an expected `effect` (`window_title`, `value`, or `selected`).

- **Reversibility gate.** Every `steps` call requires `reversible: true`,
  attesting that every step is reversible and needs no further approval. Never
  include approvals, submission, deletion, purchases, or controls not yet seen.
- **No mixed or invalid forms.** Mixing top-level `element_index`/`effect` with
  `steps`, passing fewer than 2 or more than 4 steps, omitting `reversible: true`,
  passing unknown fields, passing `steps` on another operation, or setting
  `background_only: true` refuses before any input.
- **Unambiguous re-matching between steps.** Step 1 presses the control from
  the caller's observation. Before each subsequent step (`2..=N`), the client
  inspects the fresh post-step observation and re-finds the target control (and
  any control referenced by a `value` or `selected` effect) by exact role, name,
  and hierarchy (unique in both the original and fresh observations). Both
  control lists must be complete (not partial, truncated, or missing nodes),
  because a partial list cannot show that a match is unique. Unnamed controls
  cannot be used after step 1. Missing, duplicated, disabled, hidden/offscreen,
  or hidden-text controls stop immediately before that press.
- **Control-only steps wait for an observed change and never claim `verified`.**
  After each control-only press, the client runs the bounded wait-for-change
  capture loop against the immediately preceding observation of that window
  (pauses of 100, 200, and 400 ms within ~1 second; one extra look on a
  pixel-only change). Only an observed change marks the step `changed` and
  advances to the next step; if nothing visible changes (`no_visible_change`)
  or the outcome is uncertain (`outcome_uncertain`, `step_unknown`, capture
  failure, closed/replaced window, or cancellation), the call stops immediately
  and never repeats a press.
- **Sequence route for all-checked `window_title` steps.** Before any input,
  when all 2 to 4 reversible steps declare distinct consecutive `window_title`
  effects and the cached observation is a complete tree (without editable text
  controls) whose targets are uniquely named, enabled, visible buttons, the
  client routes through `mac_sequence` (`route: "sequence"`). If
  `mac.sequence.v1` is absent before dispatch, the client falls back to
  separate checked presses; after dispatch, failures stop without falling back.
- **Reply and observation.** `isError` is `false` only when all steps complete
  (`all_completed: true`). `all_verified` and `verified_count` count only
  declared-effect steps with verified receipts; control-only steps report
  `status: "changed"` and increment `changed_count` (never `verified`). The
  reply lists `route` (`"control_presses"`, `"checked_presses"`, `"sequence"`,
  or `"press_steps"`), every step's status (`changed`, `verified`, `unchanged`,
  `unknown`, `refused`, or `not_started`), and `stop_reason`, plus one final
  `observation_update` (compared against the original baseline) when
  `include_observation` is `true`. Single-press replies stay unchanged.

For chaining two to four reversible steps when `mac_sequence` does not apply
(`value`/`selected` effects or windows containing editable text), see the
checked-presses recipe in [macos-sequences.md](macos-sequences.md#recipe-two-to-four-checked-presses-with-local-observation).
