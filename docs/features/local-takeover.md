# Local control of an armed Mac session

This is the native guard for an interactive operator. The session owner in
[#178](https://github.com/becksclair/sky-cua/issues/178) supplies user intent,
validated observations and transport. Ordinary MCP and JS actions, background
actions and previews never arm the guard. There is no new wire command.

The daemon session owner in #178 must admit only one interactive session at
a time, even across callers and windows. Claim that slot before arming and
keep it through pauses. Each guard has its own echo matcher and release stack.
Serialize MCP and JS writes through one writer, including the final release.
On disconnect or replacement, retain a `Control`, stop the session and wait
for `Control::wait_idle` to succeed before admitting another writer or
session. A timeout keeps admission closed. Stop and cleanup must never need
the writer lock.

- The daemon reaches the guard through `DesktopBackend::arm_local_control`.
  The [operator session](operator-session.md) arms it before its first read.
  The guard calls the session directly on activity, Escape and loss, so no
  queue or task can delay a stop. That call must return at once.
- The owner hears nothing until the monitor is ready. A failure before that is
  the error of `arm_interactive`, so the owner can try again. Escape in that
  time is an error too, and the owner must treat it as a stop. Every
  interruption is either that error or a call to the owner, never both.
- Call `Session::arm_interactive` only for an explicitly shared foreground
  control session. Refuse takeover-dependent work if it fails. No grant is
  requested. Offer a separate one-shot action only on a new request.
- **Escape stops** on the first press. A second press would delay local stop.
  Other key transitions, modifier changes, nonzero pointer movement, buttons,
  drags, tablet input and scrolling pause. The passive tap consumes nothing.
  The host can call `Control::pause` or `Control::stop` independently. Dropping
  the session on disconnect stops it even if work still holds an epoch.
- Keep the original `Epoch` with a pending plan. Select on its read-only
  `cancellation().cancelled()` during admission and transport waits. Check
  `Control::phase` for the local reason. Never give a late answer a new epoch.
- Do the usual target, layout, permission and effect checks. Reserve only one
  prepared primitive in `Epoch::dispatch`. A reservation already in flight
  can finish. Treat its effect as unknown until observed and never retry it.
  Use `post_pair` for prepared HID key, modifier or left/right mouse pairs and
  `post_motion` for movement or scroll. Drags are unsupported. Never route
  them through `dispatch`. Use the existing HID source with local
  suppression disabled. Release nested holds in reverse order with
  `Held::release`. Cancellation takes the same callbacks without waiting for
  caller drop, the desktop writer, overlay or host. A drain acknowledges the
  release posts. It cannot certify delivery to an app.
- A pause stays in force. Once idle, call `resume_after_user_request` only on
  explicit user intent, obtaining a fresh validated observation inside its
  closure. Intervening input invalidates it. An asynchronous observation uses
  `LocalControl` instead: read `mark` first, and pass it to `ready` with the
  finished observation. The same checks apply. A terminal stop requires a new
  opt-in session.

The listener examines event metadata and the Escape predicate. It stores
no observed key codes, text, coordinates or app content. A one-use match
requires this process, a pending event tag, type, timestamp and a short local
time window. Ambiguity pauses conservatively. This does not authenticate a
physical device. The listener also checks secure input, posting and listening
access, console/session state, login window, sleep and user-switch notifications,
tap liveness and a watchdog. Loss stops the session without automatic rearming.
The OS may cache a permission preflight. Revocation can therefore go
undetected until a tap or session check fails. A lost posting grant or
a hung OS can prevent a cleanup post from taking effect.

## Reproduce

Run `just verify-rust` and `just verify-macos-smokes takeover`. The latter
needs a disposable Sky Box guest with existing permissions. It never grants
them. The guest runs an archived native probe and a separate AppKit fixture.
Two uninterrupted characters exercise normal release. Sixty trials alternate
direct stop and untagged synthetic scroll during key, button and Shift holds.
The fixture checks text length, every transition and the release count. The
checker must also reject inserted text, duplicate ups and an omitted up.
Before arming, require five seconds of stable foreground and hit-test samples
with no modifiers or buttons down. The fixture renders its own content before
and after the trials. These snapshots document app state only. They cannot
prove which pixels were visible on screen or whether a window was covered.

Timing records use one monotonic clock per trial, from direct request or
synthetic event post to controller entry, hold, release drain and an in-process
host waiter. They do not measure transport, physical hardware or the installed
operator. Keep the fixture logs and screenshots private. Physical overlap,
lock and fast user switching still require separate device validation.
