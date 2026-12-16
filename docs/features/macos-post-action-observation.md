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

- `desktop_action` recommends `operation="press"` by `element_index` with an
  expected `effect` (`window_title`, `value`, or `selected`) to verify the
  transition in one call. When the control is known but the expected effect is
  not one of those kinds, it directs agents to `operation="activate"` (which
  invokes `AXPress`) or `operation="perform_action"` for another named or
  indexed Accessibility action (such as `showmenu`, `pick`, `increment`, or
  `decrement`).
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
- **No false verification.** Post-action updates report `changed` or
  `unchanged` (or `observed` when no baseline was cached). Only a checked
  `press` receipt (`effect.outcome`) reports `verified`.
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

## Multi-Step Checked Presses (`steps`)

On macOS, `desktop_action(operation="press")` accepts either a single
`element_index` + `effect` or `steps`: an ordered array of 1 to 4 objects, each
with `element_index` and `effect` referencing the single observation named by
`appshot_id` and `snapshot_id`.

- **Reversibility gate.** Sending 2 to 4 steps requires `reversible: true`,
  attesting that every step is reversible and needs no further approval. Never
  include approvals, submission, deletion, purchases, or controls not yet seen.
  Single-press calls and 1-step `steps` calls do not require `reversible`.
- **No mixed or invalid forms.** Mixing top-level `element_index`/`effect` with
  `steps`, passing 0 or more than 4 steps, passing unknown fields, or setting
  `background_only: true` refuses before any input.
- **Unambiguous re-matching between steps.** When running separate checked
  presses, the client takes a fresh exact-window capture before each subsequent
  step and matches the next pressed control (and any control referenced by a
  `value` or `selected` effect) by exact role, name, and hierarchy (unique in
  both the original and fresh observations). Both control lists must be
  complete, because a partial list cannot show that a match is the only one.
  Unnamed controls cannot be used after step 1. Missing, duplicated, disabled,
  or hidden-text controls stop before that press.
- **Stop on first non-verified step.** The call stops immediately on any
  `unknown`, `refused`, cancellation, closed/replaced window, or 10-second
  budget exhaustion (never starting a press without enough time left for its
  1.5-second deadline). The final observation can add up to five seconds.
  Verified steps are never repeated or undone.
- **Reply and observation.** `isError` is `false` only when all steps verify;
  otherwise `isError` is `true` and the reply lists `route` (`"sequence"` or
  `"checked_presses"`), every step's status (`verified`, `unknown`, `refused`,
  or `not_started`), `verified_count`, and `stop_reason` so verified steps are
  not repeated. One final `observation_update` (compared against the original
  baseline) is attached when `include_observation` is `true`. Single-press
  replies stay unchanged.
- **Sequence route.** Before any input, when 2 to 4 reversible steps all expect
  distinct consecutive `window_title` transitions and the cached observation is
  a complete tree (without editable text controls) whose targets are uniquely
  named enabled buttons, the client uses `mac_sequence` (negotiating
  `mac.sequence.v1` and its companion capabilities). If the capability is
  absent before dispatch, the client runs separate checked presses; if a
  dispatched sequence is refused, fails, or returns an inconsistent or unknown
  receipt, it reports the result and stops without falling back to separate
  presses.
