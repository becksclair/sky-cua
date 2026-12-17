# Verified macOS press sequences

The service accepts one non-idempotent `mac_sequence` request over a dedicated
NDJSON connection. The [wire fixture](../../crates/sky-cua-platform/tests/fixtures/mac-sequence-v1.json)
shows an uncertain second press. Use a fresh deadline in Unix milliseconds
within five seconds. The earlier of this deadline and the CUA turn deadline
covers the queue, checks, writes and readbacks. Native cleanup may run longer.
Leave the connection open through the full response. Closing its write side
or cancelling the same session and turn stops further dispatch.

Use this only for two to four known, reversible decisions. The caller attests
reversibility for the exact button names in `reversible_presses` and supplies unique step IDs.
Do not include approvals, submission, deletion, purchases, navigation to unseen
controls or actions that need further interpretation. Accessibility cannot
establish the business consequences of a press. If reversibility or the next
result is unclear, stop and observe. Only a focused, ordinary document and
ordinary enabled AX buttons in a small, complete, stable tree are supported.
Any editable text control in that tree disqualifies the whole window.
Strict background requests refuse without input or cursor feedback.

Each index refers to a retained object in the same original, session-owned
window AppShot. The live order may change. The service checks that the original
objects still have the same identities, parents, capabilities, state and
geometry. The window's own linked static title label can resize in width to
fit the verified title. The original object must remain linked through
`AXTitleUIElement`. Without a link, every non-window node must stay
unchanged. Other text that echoes the title gets no exception.
Each exact expected window title must differ from its predecessor.
The first baseline comes from the observation. Subsequent baselines come from
verified effects. Titles provide evidence only. A matching title does not
identify a target or authorize a write.

Before every press the service also checks the original observation again. If
the service process, the session, a grant, the application process or the
displays changed, the sequence stops with `refused` before that press. Earlier
verified steps stay in the receipt.

Only `complete` confirms all steps. Inspect the ordered `verified` prefix,
`last_possible_write` and `skipped` together. An unknown write is outside
both lists. `revision` is the latest verified read serial, never a new
observation. Neither a lost response nor cancellation after dispatch proves
that nothing happened. Never replay, roll back or switch to a point action.
Observe again before a new decision.

The in-process executor accepts an optional bounded progress sender. Reserve
four slots and consume the verified evidence in order. Closing the reader or
exhausting capacity stops continuation without blocking the writer. Cancel
through the turn token and await the executor to completion.

After a possible write, a deadline, a cancellation or the loss of the progress
reader stops the sequence with `unknown`. The step stays out of `verified` and
the press is never repeated. What later AppShots may assume depends on the
native step:

- If it was still running, its input stays unconfirmed.
- If it had already returned its proof, the effect was read back and that proof
  stays valid. The receipt still reports `unknown`.

See "Earlier input" in [macos-desktop-backend.md](macos-desktop-backend.md).

Each `elapsed_us` covers one guarded step: validation, dispatch and local
verification. It excludes the wait for the writer, the observation check
before each press and the reply, so the sum of the steps is less than the time
of the call. Compare routes by whole-job time, which includes all of them.

Cursor feedback can publish the intended target during preflight. It proves
neither dispatch nor an effect. Use the verified prefix for completion.

## Recipe: two to four checked presses with local observation

`mac_sequence` is intentionally narrow: every step must be an ordinary `AXButton`
whose expected effect is a `window_title` change, and any editable text control in
the window disqualifies the whole window. When an application falls outside that
envelope — for example, a window that contains editable text, or steps whose
expected effect is a control `value` or `selected` change — use **two to four
separate checked presses with a local observation between them** instead of
falling back to unchecked clicks:

1. **Negotiate capabilities** from `health`: require `mac.effect.v1` for checked
   presses (and `mac.compact_map.v1` if the socket caller reads bounded compact
   control maps directly).
2. **Ground the first step** with a fresh exact-window `mac_appshot` (or MCP
   `observe(surface="desktop")`) and retain its `appshot_id` and `snapshot_id`.
3. **Run one checked press per step** (`mac_action` with `operation: {"kind":
   "press", "element_index": ...}` and `effect: {"kind": "window_title",
   "expected": "<string>"}`, `{"kind": "value", "element_index": <n>,
   "expected": "<string>"}`, or `{"kind": "selected", "element_index": <n>,
   "expected": true | false}`, or MCP `desktop_action` with `operation="press"`
   and `effect`). Confirm `effect.outcome == "verified"` before proceeding.
4. **Re-observe locally between steps** before sending the next press:
   - Over the socket, capture a fresh exact-window `mac_appshot` to obtain the
     next `appshot_id`, `snapshot_id`, and updated element indices. (Socket
     callers that want a read-only bounded control map with explicit overlay
     `layer` markers — `window`, `dialog`, `popover`, `menu` — can negotiate
     `mac.compact_map.v1` and send `mac_compact_map` as documented in
     [mac-compact-map-v1.json](../../crates/sky-cua-platform/tests/fixtures/mac-compact-map-v1.json),
     while keeping `mac_appshot` for action fences.)
   - Over MCP, macOS actions already attach the fresh `appshot_id`,
     `snapshot_id`, and control delta by default (`include_observation=true`),
     so no extra model turn is needed between steps unless the update is
     missing or delayed.
5. **Stop at the first non-verified result.** If any step returns a
   non-`verified` effect outcome (`unknown`, `refused`, `already_at_boundary`,
   `pending`, or `no_predicate`), a refusal (`SnapshotStale`,
   `ActionRequiresPhysicalInput`, etc.), or `SKY_CUA_ACTION_OUTCOME_UNKNOWN`,
   stop immediately. Never replay, roll back, or switch to a blind coordinate
   click; take a fresh observation before deciding the next action.

Keep the same reversibility discipline as `mac_sequence` (two to four known,
reversible decisions; never chain irreversible commits, deletions, or
purchases). In the four-step keypad benchmark (`overseer#205`), four checked
presses with local observations completed in 861 ms versus 776 ms for a single
`mac_sequence`, preserving nearly the same latency while supporting `value` and
`selected` effects and windows with editable text.

## Guest acceptance

Use the stock Sky Box queue with a pinned, verified Darwin archive. Set
`MACOS_QA_ARCHIVE` to its absolute path and `MACOS_QA_SUITE=sequence`, then
run `sky-box test -- sequence --repetitions 100`. The two installed synthetic
apps record their own callbacks and title changes. The test client runs a
scripted plan, four independently grounded checked presses and one planned
set of pointer actions. The default cursor remains enabled. Cold samples,
fault controls and warm attempts are distinct in `trials.jsonl`. Timing begins
before the first capture and includes plan construction. `outside_steps_us`
is the part of a sequence call that no `elapsed_us` covers. Keep the final app
change, verified completion and final observation separate. The `unplug` control
removes a second display while the second press reads its effect back. The third
press must be refused although the window and its controls did not change. Keep all captures
and event payloads private.
