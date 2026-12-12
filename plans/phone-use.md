# Android acceptance still open

See [implemented behavior and evidence](../docs/features/phone-use.md) and
[the direct transport](../docs/runtime/phone-control-v2.md).
Inspect the staged package and read back installed MCP `tools/list`.
Cover Galaxy S26 Ultra and Redmi Pad 15 Pro. The tablet gate needs
HyperOS 3.1 or equivalent on Android 16 (API 36). API 35 is baseline evidence only.

## Adversarial coverage

- Device routing: no devices, one device, multiple devices, default serial set,
  serial omitted with multiple devices, wrong serial, emulator plus physical
  phone, USB and wireless instances of the same phone, Galaxy S26 Ultra and
  Redmi Pad 15 Pro model/property differences.
- ADB state: missing adb, unauthorized device, offline device, ADB server down,
  malformed `adb devices` output, pairing wrong code, pairing wrong port,
  mDNS unavailable, wireless disconnect mid-action, screenshot command failure,
  text input escaping failure.
- Snapshot safety: stale snapshot id, snapshot from another session, snapshot
  from another serial, orientation change after snapshot, device resolution
  change after snapshot, action outside screen bounds, negative coordinates,
  NaN or infinity if numeric parsing permits them.
- Capability safety: stale capability profile, permission enabled after connect,
  permission revoked after connect, companion updated mid-session, orientation
  change after profile, display-size change after profile, action offered while
  backend capability is unavailable.
- Cursor safety: cursor update before failed action, cursor leaked across
  devices, synthetic cursor included in unrelated screenshot, host-visible
  overlay not hidden during capture, phone-native overlay still visible after
  disconnect.
- Companion state: app not installed, app version mismatch, listener conflict,
  package signature/hash mismatch, auto-install failure, link
  timeout, malformed JSON, invalid credentials, accessibility disabled, notification
  access disabled, service killed mid-request, accessibility tree too large,
  notification burst, notification content redacted, notification/action id
  expired before action, inline reply unavailable after observation.
- App-management state: app with no launcher activity, disabled app, missing
  package, bad intent URI, force-stop denied or ineffective, APK install
  failure, split APK install failure, multi-package install failure, APK
  downgrade rejection, test APK flag required, runtime permission grant ignored,
  setup settings activity missing or OEM-moved.
- scrcpy state: missing binary, codec failure, process crash, external window
  adopted then closed, window resized, letterboxing, device rotation, host scale
  change, V4L2 missing or busy.
- Sensitive output bounding: notification text, accessibility tree text,
  screenshots, pairing codes, and auth tokens must not be written into committed
  artifacts or unbounded logs.

Record pass, blocker or unavailable hardware and permissions for each category.

## Full live acceptance

- `scripts/live_phone_use_smoke.py --profile full --serial <serial>` passes from
  the installed MCP surface on at least one real Android phone or emulator.
- `scripts/live_phone_use_smoke.py --profile full --serial <redmi-tablet-serial>`
  passes from the installed MCP surface on the Redmi tablet target, or the
  report records the exact blocker and leaves the Redmi
  tablet/API 36 lane incomplete.
- The final smoke report records adb version, Android version, companion version
  if installed, scrcpy version if used, connection kind, cursor planes proven,
  and skipped profiles.
