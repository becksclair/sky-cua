# Autonomous Companion Direct

The [direct link](../docs/runtime/phone-control-v2.md) supports
[LAN endpoints](../docs/runtime/direct-lan.md). Verify enrollment across a
lost acknowledgement and a reconnect after Android commits credentials.
No pending device may dispatch control. Keep ADB serials separate from
enrolled device identities.

## Validation

- Rust/Kotlin protocol fixture parity, malformed/replayed proof tests, loopback
  integration, and disconnect/supersession cases.
- Physical outbound link across backgrounding, screen-off, network changes, and
  reboot then first unlock, with the service ADB path invalid. On the Galaxy S26
  Ultra, whole-package process death requires Android or the user to recreate the
  package and then use the visible Retry action; the Companion reports
  `process_death_autorestart=false` rather than promising an OEM restart.
- Digest/length verification, interrupted-write cleanup, bounded queues,
  latency/backpressure measurements, and artifact expiry.
- Feature-specific emulator and Galaxy S26 Ultra acceptance.
- Full deterministic suite, compatibility regressions, deep ultra-review, then
  standalone autoreview as specified by the implementation request.

## Idempotence and Recovery

Non-idempotent actions are never automatically replayed. Disconnect aborts
incomplete writes. Idempotent finite reads may restart from byte zero. Every
command, result, event, and chunk is rejected when its link epoch is stale.
