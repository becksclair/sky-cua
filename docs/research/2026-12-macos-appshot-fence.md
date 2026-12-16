# When a macOS AppShot can claim one state

A macOS AppShot reads its image and its Accessibility (AX) tree separately.
This note records how the service decides that both describe one state, and
what the guest tests showed. The rules are in
[Observation status](../features/macos-desktop-backend.md).

## Findings

Tested on macOS 26.6.2 (25G83) in the Sky Box guest, with the fixture
`scripts/macos_qa/Fence.swift`. It draws one counter, exposes another through
AX, and logs every pair that existed.

- **A still window sends nothing.** After the startup repaints, a
  ScreenCaptureKit stream made no callback for 3.3 seconds. It sent no idle
  sample either. Silence therefore cannot show that a window stayed unchanged
  up to a certain time.
- **A new screenshot can.** The service requests one 50 ms after the second AX
  walk and compares it with the preview frame. After 30 real changes, each such
  screenshot showed the new pixels.
- **Title bar buttons differ.** A one-shot screenshot and a preview frame drew
  them differently in an unchanged window. A window with them never qualified.
  The comparison stays exact, because a tolerance or a mask could hide a change.
- **Permission checks were the largest cost of a sample.** Screen Recording and
  Post Event each took about 6 ms on the host. One read now asks once. Screen
  Recording is checked again before publication.

## Results

The live test used build `8360545b`. It recorded 463 AppShots in the main
fixture and 20 on a separate window with title bar buttons.

| Case | AppShots | `verified` | Reads discarded |
| --- | --- | --- | --- |
| Still window, no preview | 40 | 0 | 0 |
| Still window | 40 | 34 | 8 |
| One change to pixels, AX or both | 30 | 29 | 30 |
| Change and back without a notification | 10 | 0 | 10 |
| Random changes | 240 | 216 | 47 |
| Pixels change late in the read | 40 | 39 | 28 |
| Window moved, or sheet opened or replaced | 15 | 0 | 15 |
| Before any input | 10 | 10 | 0 |
| After a click refused as stale | 10 | 4 | 6 |
| After a click without a readback | 10 | 0 | 0 |
| After a checked press and a repaint | 10 | 10 | 0 |
| Title bar buttons (separate run step) | 20 | 0 | 2 |

The suite requires at least 15 discarded reads during 40 late changes.
This run discarded 28. All 10 AppShots after the click without a readback
reported `effect_unconfirmed`. None of the 10 after the refused click did.

The table omits eight additional AppShots. Three covered button presses
and five covered the window with an identical sibling.

No AppShot claimed `verified` for a pair that never existed. Ten AppShots
combined two states and all were `unverified`. Five involved a sheet and five
involved a window with an identical sibling whose AX state was unavailable. The fixture counted
three presses of the button and one rename, one for each accepted input.

| Read of a still window | p50 | p95 |
| --- | --- | --- |
| Without a preview | 52.5 ms | 71.9 ms |
| With a preview | 113.4 ms | 121.5 ms |

The second row includes the 50 ms wait and the second screenshot. MCP and
JavaScript requests open no preview, so they do not pay for it.

Compared with 0.12.14 through the service socket, 120 alternating pairs had a
paired difference of -17.2 ms at p50 and -8.2 ms at p95. The host was busy, so
treat this as provisional.

## Earlier attempts

- The first version compared a window with ordinary title bar buttons. It never
  reached `verified`.
- The second waited for an idle report from the stream. Each of 40 reads of a
  still window ended without `verified`, and most waited the full 250 ms.

## Limits

- An app can change its AX state before the read, send no notification during it
  and repaint after the second screenshot. That AppShot can look steady.
- A grant revoked and restored between two samples is not noticed.
- No status authorizes input. Each action checks its target again.

## Reproduction

Set `MACOS_QA_ARCHIVE` to the build under test and `MACOS_QA_FENCE_BASE` to the
release archive to compare with. Run `just verify-macos-smokes appshot-fence`
in the Sky Box guest, then release the lease. Keep the captures and logs in
private Sky Box evidence.
