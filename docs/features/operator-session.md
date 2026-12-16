# Operator session

An internal session that lets a host plan while the daemon reads one shared
Mac window and runs verified presses. It is the base for
[#178](https://github.com/becksclair/sky-cua/issues/178). No socket request or
binding reaches it yet. [#179](https://github.com/becksclair/sky-cua/issues/179)
owns the public binding.

| File under `crates/sky-cua-service/src/daemon` | Owns |
| --- | --- |
| `operator/contract.rs` | Version 1 messages and events, and the line reader |
| `operator/machine.rs` | `Machine`: phases, grants, admission and the event journal. No I/O |
| `operator/mod.rs` | `Operator`, `Control`, `Consent`, `Subscriber` and the session loop |
| `operator/transcript-v1.json` | One synthetic session that contains every event type |
| `sequence.rs` | `SequenceWatch`, which reports steps and ends a plan between them |

## Who can do what

- **`Consent` grants and resumes.** It stays with whatever represents the
  user's decision. No message can do either.
- **`Control` only reduces authority**: stop, pause and revoke. It takes one
  short lock and never waits for the writer, a model, a subscriber or cleanup.
- **`Operator` is the host connection.** Dropping it stops the session.
- **`Subscriber` reads events.** The journal keeps the last 64. A reader that
  falls behind is told how many it missed and delays nobody.

Preview, mutation and guidance are separate grants with their own expiry and
generation. Only mutation starts reads and commands.

The daemon holds one session at a time across all callers and windows. The slot
stays taken through pauses and until the last native step has drained.

## When a command can run

A command carries an increasing ID, a complete `MacSequence` and the `basis`
it was planned from. All of these must hold at once:

- its whole line arrived, from the caller and for the session that began
- its ID is newer than every earlier one, including refused ones
- the session is `Ready`, so nothing is running, paused or closing
- observation, intent and control numbers all equal the current basis
- the mutation grant is live
- window and snapshot are the ones just observed, and the plan is valid

Admission uses up the observation. The existing executor then takes the desktop
lane and checks owner, target, displays and each effect as it does for any
other sequence. Nothing queues behind a running command, because the next
observation does not exist yet.

## Phases

| From | Trigger | To | Event |
| --- | --- | --- | --- |
| none | begin | `Stopped` | `begin` |
| `Stopped` | mutation granted | `Observing` | `revision` |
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

`closed` is always last and follows the native drain.

## Two kinds of stop

Pause, stop, revocation and expiry cancel the native step at once. A press that
has already gone out then has no accepted proof, so it ends as `unknown` and
closes the session.

New intent and a command cancel end the plan at the next step boundary. The
step in flight finishes and proves its effect, so steering keeps the session
usable. One press from the old plan can therefore still land after new intent.
Its `verified` event then says `after_intent`.

## Not built yet

- **Local takeover.** `sky-cua-macos::takeover` is not connected to the daemon.
  Escape and user activity do not reach this session.
- **Session presence.** The loop does not hold or refresh it.
- **Overlap.** Reads are whole AppShots, and planning starts after `ready`.
- **Content for the planner.** `ready` names the observation only.
- **Live proof.** Nothing here has run against a real window.
