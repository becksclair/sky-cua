# Operator session

An interruptible macOS session that lets a host plan while the daemon reads one
shared window and runs verified presses or short sequences.
[#178](https://github.com/becksclair/sky-cua/issues/178) built the internal
state machine and native drain loop;
[#179](https://github.com/becksclair/sky-cua/issues/179) exposes it publicly
over the negotiated `mac.operator_session.v1` service socket RPC,
`sky-cua-client`, the macOS `desktop_operator_session` MCP tool, and
`@heliasar/sky-cua` (`sky.openOperatorSession` / `sky.compactMap`).

| File | Owns |
| --- | --- |
| `crates/sky-cua-platform/src/model/operator_session.rs` | Shared `mac.operator_session.v1` wire models, bounds, and action validation |
| `crates/sky-cua-service/src/daemon/operator/contract.rs` | Version 1 internal framing and line reader |
| `crates/sky-cua-service/src/daemon/operator/machine.rs` | `Machine`: phases, grants, admission and the event journal. No I/O |
| `crates/sky-cua-service/src/daemon/operator/mod.rs` | `Operator`, `Control`, `Consent`, `Subscriber` and the session loop |
| `crates/sky-cua-service/src/daemon/operator/public.rs` | Public `mac.operator_session.v1` manager, direct full-access grants, `read_only` sessions, settle-window `Resume`, and `caller_token` isolation |
| `crates/sky-cua-service/src/daemon/operator/transcript-v1.json` | One synthetic session that contains every event type |
| `crates/sky-cua-platform/src/early_read.rs` | The hook that hands out a tree before its pixels |
| `crates/sky-cua-platform/src/local_control.rs` | What the session needs from the [local takeover guard](local-takeover.md) |
| `crates/sky-cua-service/src/daemon/sequence.rs` | `SequenceWatch`, which reports steps and ends a plan between them |
| `crates/sky-cua-mcp/src/mcp_tools/operator_session.rs` | macOS-only `desktop_operator_session` MCP tool handler |
| `packages/sky-cua-js/src/targets/mac.ts` | Typed `openOperatorSession(...)` handle and `compactMap(...)` client API |

## Who can do what

- **`Consent` grants and resumes.** On the internal stream protocol, no
  planner message can grant or resume authority. On the public
  `mac.operator_session.v1` IPC surface (`public.rs`), `PublicOperatorManager`
  owns `Consent` for the authenticated local session owner (identified by the
  session-scoped `caller_token`), granting full authority on `open` in `full`
  mode and resuming via `resume` after the quiet-input settle window.
- **`Control` only reduces authority**: stop, pause and revoke. It takes one
  short lock and never waits for the writer, a model, a subscriber or cleanup.
- **`Operator` is the host connection.** Dropping it stops the session.
- **`Planner` reads controls.** It sees the current observation's control map
  and nothing else.
- **`Subscriber` reads events.** The journal keeps the last 64. A reader that
  falls behind is told how many it missed and delays nobody.

Preview, mutation and guidance are separate grants with their own expiry and
generation. Only mutation starts reads and commands.

The daemon holds one session at a time across all callers and windows. The slot
stays taken through pauses and until every read and press has drained and the
takeover guard is disarmed.

The session runs in a task of its own. A transport that goes away closes the
session and cannot cut its native work short. The daemon does not exit for
idleness before the drain either.

Limits:

- On daemon shutdown, `ServiceDaemon::shutdown_operator` stops any active
  public operator session and awaits native drain (bounded by
  `SHUTDOWN_DRAIN_TIMEOUT`) so local takeover event taps are disarmed before
  exit. Internal stream callers (`serve_operator`) remain responsible for
  closing their own stream on shutdown.
- A read has a deadline of 30 seconds. After that it is abandoned and counts as
  drained, so `closed` can come before the native read has ended. A press has no
  such limit and keeps the slot.

## When a command can run

A command carries an increasing ID, the `basis` it was planned from and one
complete plan: a `MacSequence` of two to four steps, or one press. A press runs
as a checked `mac_action`. All of these must hold at once:

- its whole line arrived, from the caller and for the session that began
- its ID is newer than every earlier one, including refused ones
- the session is `Ready`, so nothing is running, paused or closing
- observation, intent and control numbers all equal the current basis
- the mutation grant is live
- window and snapshot are the ones just observed, and the plan is valid

Admission uses up the observation. The existing executors then take the desktop
lane and check owner, target, displays and each effect as they do for any other
caller. Nothing queues behind a running command, because the next
observation does not exist yet.

## The person at the Mac

The first read arms the local takeover guard. A read needs a mutation grant, so
nothing is monitored before consent. The guard then stays armed until the
session ends. If it cannot be armed, the session pauses as `unmonitored` and
runs no command. The next resume tries again. Escape while the guard is
starting still ends the session.

| What happens | The session |
| --- | --- |
| Escape | closes as `escape` |
| Any other key, click, scroll or pointer movement | pauses as `activity` |
| Monitoring, the console session or the screen is lost | closes as `monitor_lost` |

The guard's own thread makes that call. It takes only the session's state lock,
which nothing holds across a wait.

After a pause, the guard is armed again only by a finished read that began after
the resume. Input during that read pauses the session again, and so does a key
or button that is still down at the end.

Limits:

- Resuming right after physical input can be followed by trailing pointer or
  key motion, which would pause the session again immediately. Public
  `mac.operator_session.v1` `resume` therefore waits for a bounded quiet-input
  settle window (`settle_ms`, default `300 ms`, max `2000 ms`, checking no held
  keys/buttons and no new interruption ticks) before calling `Consent::resume()`
  and re-observing.
- Physical input that another agent sends to another window looks like the
  person's and pauses the session. An Escape sent that way ends it.
- The session's own presses use Accessibility and create no input events. A
  future command that posts input must go through the guard's `Epoch`, and the
  session must then wait for `Control::wait_idle` before it closes.

## Other writers

While the mutation grant is live, paused or not, every other caller's write to
the shared window fails with `WindowInOperatorSession`. That covers
`mac_action`, `mac_sequence`, desktop actions, window activation and a drag that
ends in the window. A desktop drag from another window is refused unless it
would end inside that window. The check runs with the desktop lane held, so a
write that queued before the grant is refused too.

Reads, stops, cancels and writes to other windows work as before. A read by
another caller still replaces the latest snapshot, so it can make a command end
as `refused`.

The check applies expiry and the 60 second idle limit itself. Revocation, a
stop, expiry, idleness and a lost session all free the window, even when nothing
serves the session.

A drag is checked before the button goes down. If the shared window comes to the
front after that, the drag stops but its button is released where it stands,
which can be over the shared window.

The check does not cover browser tools, which do not use the desktop lane. A
sheet with its own window ID counts as another window.

## Planning before the pixels arrive

The Accessibility tree is complete before the screenshot is. `planning` then
announces the snapshot, and `Planner::controls` returns its control map: the
window title, and the index, role, name, state and actions of each control. It
leaves out values, text, positions and native references. Over the public
`mac.operator_session.v1` IPC (`open`/`poll`/`propose`/`resume` with
`include_controls: true`), the daemon returns this `OperatorControlMap` to the
session owner alongside `basis` and `snapshot_id`.

A command sent before the read has finished is refused as `not_ready`. There is
one way to a running command: the finished observation.

`ready` carries `early_read_holds`.

- **True:** the controls of the last `planning` event come from the same read as
  this observation, and the daemon saw nothing in that read contradict them. The
  host sends the plan it already made, with the basis it was planned from.
- **False:** the basis is new. The host plans again. An old plan sent anyway is
  refused as `stale`.

The host must never copy a newer basis onto an old plan. If `revise` arrives
between `planning` and `ready`, the flag can be true while the intent number has
moved. The old plan is then stale, because it follows the old intent.

On a Mac both events use one Accessibility read, so comparing their controls
could not find a change. The flag depends on what can differ:

| The daemon saw | Result |
| --- | --- |
| A change of window, owner, display or sheet | The read is discarded. The next one has its own snapshot and `planning` |
| `semantics_changed` or `frame_changed` | The first such read is discarded. A second in a row is accepted, and the flag is false |
| The window in two places, although it ended where it began | The flag is false |

`frame_changed` counts because a repaint ends the check before the controls are
read again, so a change in them would go unreported.

The other causes leave the flag true. `focus_changed` says which window is in
front, not what it shows. The rest only say that something could not be
confirmed, and an ordinary window always has one of them.

True is therefore no proof that the window is still the same. Without a live
preview from another caller, the daemon cannot see a change in the controls at
all. A sequence compares the whole live tree before each press. A single press
checks only its own control.

### What an observation needs

The session asks for exactly what `run_sequence` asks for:

- the Accessibility tree is complete and its projection is not truncated
- `reuse` is `revalidate`, so the read had Accessibility access

Neither asks for `verified`, which needs a live preview. Ordinary windows are
therefore `unverified` and still qualify.

### Left out: waiting plans and a session preview

An earlier version let one command wait inside the daemon for the read to
finish, and opened a preview so that the read could be `verified`. Both were
removed:

- **It saved no time.** In all 28 recorded runs the read had finished before the
  plan arrived.
- **Ordinary windows never qualified.** A window with standard title bar buttons
  reached `verified` in 0 of 20 reads, as
  [the fence research](../research/2026-12-macos-appshot-fence.md) shows.
- **It slowed every read.** A live preview adds about 61 ms to the read of a
  still window: 113.4 ms instead of 52.5 ms at the median.

## Phases

| From | Trigger | To | Event |
| --- | --- | --- | --- |
| none | begin | `Stopped` | `begin` |
| `Stopped` | mutation granted | `Observing` | `revision` |
| `Observing` | Accessibility part of a read | `Observing` | `planning` |
| `Observing` | usable read | `Ready` | `ready` |
| `Observing` | failed or read-only result | `Paused` | `paused` |
| `Ready` | command admitted | `Working` | none |
| `Working` | step proven | `Working` | `verified` |
| `Working` | all steps proven | `Observing` | none |
| `Working` | new intent, then step boundary | `Observing` | `revision`, `superseded` |
| `Working` | cancel, refusal or deadline | `Observing` | `cancelled` |
| `Observing`, `Ready`, `Working` | pause | `Paused` | `paused` |
| `Paused` | consent resumes after the drain | `Observing` | `revision` |
| any open phase but `Paused` | mutation revoked or expired | `Stopped` | `revision` |
| `Working` | uncertain write | `Closed` | `unknown`, `closed` |
| any open phase | stop, disconnect, idle or bad input | `Closing`, then `Closed` | `closed` |

`closed` is always last and follows the native drain. A stop takes effect before
that: from then on the session takes no input, starts nothing and reserves no
window.

## Two kinds of stop

Pause, stop, revocation and expiry cancel the native step at once. A press that
has already gone out then has no accepted proof, so it ends as `unknown` and
closes the session.

New intent and a command cancel end the plan at the next step boundary. The
step in flight finishes and proves its effect, so steering keeps the session
usable. One press from the old plan can therefore still land after new intent.
Its `verified` event then says `after_intent`.

## Speed

The target is four verified actions in under 1,000 ms. These are bounds from 28
recorded warm DeepSeek runs, not measurements of this code. The
[guest trial](#result) measured it.

| Plan | Median | p95 | Under 1,000 ms |
| --- | --- | --- | --- |
| As recorded | 1,284 ms | 1,406 ms | 1 of 28 |
| Plan from the end of the Accessibility read | 1,240 ms | 1,359 ms | 1 of 28 |
| Also start the first step before the whole plan arrives | 1,161 ms | 1,322 ms | 2 of 28 |

Overlap alone did not reach the target because each AppKit `NSButton` press
kept `AXPerformAction(AXPress)` blocked for 115–175 ms on its visual highlight
delay after the action callback had already updated the window title, and each
step also repeated full TCC `permissions::status()` queries and redundant
Accessibility lane round-trips. Unifying each sequence step onto one lane job,
using `permissions::accessibility()` on Accessibility-only checks, reusing the
live walk's raw attributes, scoping window enumeration to the target PID, and
verifying `AXTitle` concurrently while AppKit finishes its post-action
highlight (draining every press handle before the sequence finishes or any
subsequent lane job runs) brought all 28 runs under 1,000 ms in the
[guest trial](#result).

Starting steps from a partial plan is left out. It saves 5.6 to 35.3 ms at the
median and gives up checking the whole plan before the first press.

## Guest trial

`just verify-macos-smokes operator` runs seven sessions, one after another,
against a synthetic AppKit window in a disposable Sky Box guest. It uses the
real backend, a scripted planner and no model. Every command is sent once.

| Session | What happens | Ended by |
| --- | --- | --- |
| `unmonitored` | The window turns on secure input, so macOS lets nothing listen and the monitor cannot arm. Then a resume and one sequence | a `stop` message |
| `runs` | Eleven sequences of four verified presses | a `stop` message |
| `delays` | 28 pairs of sequences. The planner waits the recorded planning time of a model run, once from the early read and once from `ready` | a `stop` message |
| `escape` | Escape while the third press is being checked | Escape |
| `activity` | Another key during a read, then a resume and one sequence | the transport closing |
| `dropped` | One sequence | dropping the server task |
| `last` | One sequence | `Control::stop` |

The window logs each press and each input event itself, and a helper process
posts the keys. `live_operator_session` records the daemon's claims, and
`scripts/macos_qa/operator_session.py` matches them with the window's log. The
trial fails if

- a press is missing, happens twice, or falls outside its command and its proof
- the next read of the window's title does not count every press
- a command ends as anything but the expected event
- a command runs before the monitor is armed, or while it cannot arm
- anything reaches the window after Escape or during the pause, for one second
- the paused read is used, or an old plan is accepted after the resume
- an event tap exists before consent, is missing at a session's first
  observation, or is still there one second after `closed`
- a key, button or process is left over
- the window logs input that the trial did not send

`evidence/operator.json` holds the times of a release build in one guest. No
model runs. `observe_plan_act` covers a read, a recorded planning time and four
proven presses, so it can stand beside the bounds above. It is still not a model
run, and the window is a different one.

The trial runs in the test binary `live_operator_session`, with the grants that
the guest image already gives `tart-guest-agent`. It reads their status and
never asks for one. It does not show

- the installed service's permissions or public IPC startup path (covered
  separately in the installed-client proof under [Public API](#public-socket-cli-mcp-and-javascript-api-macoperator_sessionv1)
  below)
- input from a physical keyboard. The keys are posted at the HID level by
  another process, as in the [local takeover](local-takeover.md) trial
- a stop while a press is on its way to the app. Both interruptions are placed
  where the result is certain
- the daemon's socket, or any caller other than this test
- that the monitor's tap is gone when `closed` arrives. The monitor can stop
  nothing from then on, and its thread removes the tap shortly afterwards
- lock, sleep, user switching or a monitor that the system disables

### Result

The trial passed on 17 December 2026 at `9e235dc0` (and earlier at `5b1ddb4f`
before drain-hardening fixes) in a macOS 26.6.2 guest. It had previously passed
at `a0ec5017`, `4975d51e` and `28bf7ead` before the sequence speedup (and was
also measured with temporary local profiling on `67762308`). In each run, the
window logged 286 presses, each claimed once and proven once. None arrived
while the monitor could not arm, after Escape or during the pause.

**The target of 1,000 ms is met at `9e235dc0`.** Each row is 28 sequences, from
the start of a read to the fourth proof, with the recorded planning times:

| Commit | Planning starts | Median | p95 | Under 1,000 ms |
| --- | --- | --- | --- | --- |
| `9e235dc0` | At `ready` | 659 ms | 853 ms | 28 of 28 |
| `9e235dc0` | At `planning` | 603 ms | 765 ms | 28 of 28 |
| `5b1ddb4f` | At `ready` | 642 ms | 850 ms | 28 of 28 |
| `5b1ddb4f` | At `planning` | 600 ms | 772 ms | 28 of 28 |
| `a0ec5017` | At `ready` | 1,202 ms | 1,363 ms | 0 of 28 |
| `a0ec5017` | At `planning` | 1,158 ms | 1,302 ms | 3 of 28 |
| `4975d51e` | At `ready` | 1,192 ms | 1,465 ms | 0 of 28 |
| `4975d51e` | At `planning` | 1,144 ms | 1,325 ms | 3 of 28 |
| `28bf7ead` | At `ready` | 1,247 ms | 1,420 ms | 0 of 28 |
| `28bf7ead` | At `planning` | 1,174 ms | 1,356 ms | 0 of 28 |

The early start saved 52 ms at `9e235dc0` (50 ms at `5b1ddb4f`, and 51 ms, 80 ms
and 66 ms in the earlier runs) at the median of the pairs. The bounds above
gave 1,284 ms and 1,240 ms, for other windows. None of these medians is
evidence for the 1,161 ms bound, which needs streaming that is not built.

At `9e235dc0` with no planning time at all (`runs`, n=10 warm):

| Interval (warm median) | Before (`a0ec5017` / `67762308`) | After (`9e235dc0`) |
| --- | --- | --- |
| Read to `planning` | 12.4 ms | 13.2 ms |
| Read to `ready` | 60.6 ms | 59.3 ms |
| Send to first effect | 32.6 ms | 8.4 ms |
| First effect to fourth effect | 521 ms | 36.5 ms |
| Send to fourth effect | 550 ms | 44.6 ms |
| Read to fourth effect | 606 ms | 105.2 ms |
| Fourth effect to fourth proof (includes draining all 4 `AXPress` handles) | 130.7 ms | 110.2 ms |

Breakdown of the ~540–555 ms saving across four steps (intermediate profiling
numbers come from temporary local profiling runs on `67762308`, not checked-in
artifacts):

- **Eliminating redundant TCC/AX pre- and post-press work (~125–145 ms):**
  local profiling on `67762308` showed 4 `permissions::status()` calls per step
  (~6 ms each from `CGPreflightScreenCaptureAccess` +
  `CGPreflightPostEventAccess`, ~105–135 ms across 4 steps), two separate lane
  jobs (`run_validation` then `run_effect`), duplicate `observed.validate`
  calls, unscoped `windows::candidates()`, and 16 redundant `read(handle)`
  calls on buttons already read by `tree::walk`. Removing those alone dropped
  `send_to_first_effect` from 32.6 ms to 9.3 ms and `delays` early-planning
  median from 1,140 ms to 1,013 ms in a local intermediate run.
- **Overlapping `AXTitle` verification with AppKit's post-action highlight
  (~410 ms):** in AppKit, `NSButtonCell`'s `AXPress` invokes the action
  callback and updates `window.title` in ~0.5 ms, then pumps the run loop for
  100–175 ms to animate the button highlight before returning from
  `AXUIElementPerformAction`. Dispatching `AXPress` on a bounded helper thread
  lets the AX lane verify the title transition on `AXTitleChanged` (~2–5 ms per
  step) and advance after each verified effect, then drain all four in-flight
  `AXPress` handles together in one ~110 ms wait on the final step (or on any
  error, refusal, early stop, or subsequent lane job).

At `9e235dc0`, Escape stopped the session after 9.9 ms and the other key paused
it after 0.3 ms, one sample each. The event tap was gone at most 46.5 ms after
`closed`. The packaged Darwin `sequence` suite also passed at `9e235dc0` across
`Keypad` (warm `start` → `verified` 308 ms) and `Reading List` (302 ms),
including all 28 fault controls (`covered`, `foreign`, `removed`, `duplicate`,
`branch`, `echo`, `replace`, `move`, `unplug`, `cancel`, `disconnect`,
`lost-reply`, `late`, `sheet`).

Remaining limits of this measurement: it uses synthetic AppKit windows with
scripted recorded delays (no live model). During a 4-step sequence, steps 0–2
advance while prior `AXPress` calls are still nested LIFO on AppKit's run loop
(draining together without timeout on step 3 or on any early exit, failure, or
subsequent lane job). Apps whose `AXPress` blocks the main run loop without
servicing AX messages until after returning will still wait per step while
keeping the ~125–145 ms preflight/validation speedup.

## Public socket, CLI, MCP, and JavaScript API (`mac.operator_session.v1`)

`ServiceRequest::MacOperatorSession` / `ServiceResponse::MacOperatorSession`
are negotiated behind the `mac.operator_session.v1` capability in `Health`.
Older or non-Mac daemons omit the capability so negotiated clients fail closed
with `SKY_CUA_CAPABILITY_MISSING` before sending the RPC (and non-Mac daemons
refuse direct requests with `SKY_CUA_TARGET_UNAVAILABLE`).

### Authority policy and safety invariants

- **Direct full access on `open` (`mode: "full"`, the default):** opening a
  session immediately grants `Mutation`, `Preview`, and `Guidance` authority
  for `ttl_ms` (default `60_000`, bounded `100..=600_000`) to the
  authenticated local caller with no confirmation dialog or separate
  consent-owner process.
- **Explicit `read_only` mode (`mode: "read_only"`):** observes the window and
  returns compact controls without mutation authority, without reserving the
  single-writer mutation slot, and without arming the local takeover tap.
  `propose` is refused cleanly with `refusal: "no_grant"`.
- **Cross-caller handle isolation:** `open` mints a 256-bit session-scoped
  `caller_token`. Every subsequent operation (`poll`, `propose`, `revise`,
  `cancel`, `pause`, `resume`, `close`) verifies `(session_id, caller_token)`
  in constant time; foreign callers receive `SKY_CUA_OPERATOR_FOREIGN` without
  closing or disturbing the owner's session.
- **Local takeover and direct owner `resume`:** Escape closes the session
  immediately (`Closed { reason: "escape" }`); any other local input pauses it
  (`Paused { reason: "activity" }`). The session owner can call `resume`
  directly with a configurable quiet-input `settle_ms` window (default
  `300 ms`, bounded `<= 2000 ms`, checking that no keys or mouse buttons are
  held and no new interruption ticks arrive) before calling `Consent::resume()`
  and re-observing the live window. Held or unsettled input returns
  `SKY_CUA_OPERATOR_INPUT_BUSY`. Pre-pause plans are rejected as `stale`.
- **Verified prefix without silent splitting:** `propose` runs one checked
  `press` or a 2–4 step `sequence` at the exact current `basis`. On partial
  failure, cancellation, or superseding intent, the reply reports the exact
  `verified` prefix, `skipped` step IDs, and `possible_write` (if uncertain)
  without ever splitting or replaying a failed plan as single actions.
- **Bounded lifecycle:** `poll`, `open`, `propose`, and `resume` waits are
  bounded to `<= 5000 ms`. Sessions close automatically on `ttl_ms` expiry,
  Escape, disconnect/cancellation drain, or daemon shutdown (`shutdown_operator`).

### Client surfaces

- **Rust client & CLI:** `ServiceClient::mac_operator_session(context, action)`
  and `sky-cua-client mac-operator-session <open|poll|propose|revise|cancel|pause|resume|close> ...`.
- **MCP (macOS desktop only):** `desktop_operator_session` with `operation` in
  `open`, `poll`, `propose`, `revise`, `cancel`, `pause`, `resume`, `close`.
  Negotiates `mac.operator_session.v1` + `turn.cancel`, defaults `propose` to
  `wait_ms: 4500` and `include_controls: true`, and fills omitted sequence
  `deadline_unix_ms` automatically. Not advertised on Linux/Windows or when the
  desktop surface is disabled.
- **JavaScript (`@heliasar/sky-cua`):**
  - `const session = await sky.openOperatorSession({ target, mode: "full" })`
    returns a typed handle with `poll`, `propose`, `revise`, `cancel`, `pause`,
    `resume`, and `close` (all supporting `{ signal }` cancellation and
    re-negotiating `mac.operator_session.v1` across reconnects).
  - `const map = await sky.compactMap({ target, options })` negotiates
    `mac.compact_map.v1` for read-only compact control maps.

### Live installed-client proof (Sky Box)

Verified inside a disposable macOS Sky Box Tart guest against the installed
`sky-cua-darwin-arm64.tar.gz` release archive (`Sky CUA Service.app` started
under the guest runner's existing `tart-guest-agent` grants:
`accessibility`, `screen_capture`, `post_event`) and a real AppKit `Operator`
fixture window with an independent press log and `CGGetEventTapList` tap
counter:

- **Installed `sky-cua-client` CLI (`full` mode):** `open` armed 1 event tap
  (`taps == 1`) and reached `ready` with all four buttons (`North`, `South`,
  `East`, `West`). A 4-press sequence verified all 4 presses in `348.1 ms`
  without per-step images. Sending a real HID key (`Operator person` key `0`)
  paused the session cleanly; direct owner `resume --settle-ms 300` settled and
  re-observed in `439.2 ms` with no confirmation dialog. Reusing the pre-pause
  `basis` was refused as `stale`; a fresh post-resume press verified press #5;
  a foreign `caller_token` failed with `SKY_CUA_OPERATOR_FOREIGN` without
  affecting the owner session; `close` disarmed the event tap (`taps == 0`).
- **Installed `sky-cua-client` CLI (`read_only` mode):** `open` armed 0 event
  taps, `propose` was refused with `no_grant` (no window effect), and `close`
  left `taps == 0`.
- **Installed `sky-cua-mcp` (`desktop_operator_session`):** advertised in
  `tools/list` on macOS desktop, opened a `full` session, ran a 2-step sequence
  with omitted `deadline_unix_ms` (presses #6–#7 verified), paused, resumed,
  and closed cleanly (`taps == 0`).
- **Installed `node_repl` / `@heliasar/sky-cua` JS:** `sky.compactMap` returned
  all four buttons over `mac.compact_map.v1`, and `sky.openOperatorSession`
  completed a 4-press sequence (presses #8–#11 verified), `pause`, `resume`,
  and `close`. Across all four surfaces, the `Operator` window's independent
  log recorded all 11 expected presses in exact order, with 0 remaining event
  taps and 0 held keys/buttons at teardown.

## Not built yet

- **Session presence refresh inside long internal loops.** Individual public
  `open`/`propose`/`resume` requests hold session presence on dispatch.
