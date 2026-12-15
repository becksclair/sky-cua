# Display changes and session recovery on macOS

Use a single driver. This is a measurement procedure for #79. A single-output
rehearsal cannot establish hot-plug, mixed-scale or lock behavior.

## Disposable Sky Box

With the matching Darwin archive and existing guest grants, run

```sh
MACOS_QA_ARCHIVE="$ARCHIVE" MACOS_QA_SUITE=display-recovery \
  ~/.agents/skills/sky-box/scripts/sky-box --wait 1200 test -- display-recovery
```

This moves one blue window between two positions, puts a red decoy from
another process at the old location, requires a stale refusal and checks
fresh delivery. A slow accessibility read holds the desktop lane while
the installed client queues and cancels another fenced click. The admission
log and `Cancelled` reply establish cancellation. Both windows' mouse-down
and action counts check for unintended delivery before a fresh click.
Only the guest installs the archive and runs its own daemon.

For a **separately approved disposable guest with a human at its windowed
console**, append `--manual-lock`. The test never locks or unlocks a session.
Confirm the operator can reach that guest and unlock its account before starting.
Disable recording and keep any agent desktop driver disconnected.

1. At `ready-lock`, use the guest Apple menu to lock that guest within 300 s.
2. Wait for `locked`. The harness checks the session flag and reports only
   the status of an exact test-window AppShot with AX text disabled. No
   display capture or input is requested. Unlock normally within 300 s.
3. After unlock, the blue window must become active within 10 s. At
   `ready-continue`, click Continue once on the blue fixture within 120 s
   and leave the pointer alone. The test counts that human click separately.
   It waits up to 15 s for a second of steady pointer samples. A move or a
   sampling gap over 250 ms restarts that second. A held button, modifier,
   lost focus or relock stops the check. It takes one fresh observation and
   checks the pointer and counters again before dispatch.

This checks a cancellation completed before lock. Input dispatch while locked
and recovery of uncancelled in-flight input remain untested. Release the owning
lease after the batch using `sky-box release --lease "$LEASE"`.

## Two real outputs

Use a verified installed client and running service, a primary at (0, 0)
and a second display immediately left with a negative x origin. Set different
backing scales for `mixed`. Keep the Mac unlocked. The operator owns all mode
changes and restores the original setup. Keep other drivers and service users
idle, including during reconnect. Run from the checkout with Python 3.12+.
Use a caller with existing Accessibility access for the independent hit test.
The helper exits with status 4 if it lacks access. It never prompts for grants.

```sh
private=$(mktemp -d)
PYTHONPATH=scripts python3 -m macos_qa.display_recovery \
  --client "$CLIENT" --output "$private/mixed" --phase mixed
PYTHONPATH=scripts python3 -m macos_qa.display_recovery \
  --client "$CLIENT" --output "$private/hotplug" --phase hotplug --timeout 300
```

Use a new private output path per invocation. Both runs compare the service's
display list with AppKit, move the same window and check its ID, frame, scale,
native decoded image size, blue marker, button projection, pointer and callbacks.
Use the default image bounds so this small window is delivered at backing scale.
The system-wide Accessibility hit must report a button in the expected
process. WindowServer must independently show the expected window at the point.
Coordinate the scaled partial-text check in #75 separately on this layout.

For hot-plug, unplug only after `ready-disconnect.json`, then reconnect only
after `ready-reconnect.json`. Each wait has its own timeout. The markers give
the service, overlay, target PID and window ID for passive #41 sampling.
Restore the external display at the same logical frame. Its ID may change.
The test refreshes the cursor without posting input and requires one visible
panel per current output. It preserves the pre-disconnect AppShot through
both transitions, then guards the old location with the red decoy before
trying the stale click. This checks a moved window across the cycle. It does
not require a stationary window's observation to expire on topology changes.

For each click, `measurements.jsonl` records the projected point, the
event delivered to the fixture and the pointer before dispatch, on
mouse-down and after settling. The event, the pointer at mouse-down and
the settled pointer must each be within one point per axis of the projection.
If any of these checks fails
after the fixture counts a press, the harness records `click-mismatch`
with the counters and stops without replay.

Check `measurements.jsonl` for `complete` and zero decoy callbacks. Only
sanitized measurements belong in reports. The service manages its temporary
window images. Fixture processes and their cursor are cleaned up on exit.
