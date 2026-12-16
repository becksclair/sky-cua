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

The final rule, from 423 AppShots in one run:

| Case | AppShots | `verified` | Reads discarded |
| --- | --- | --- | --- |
| Still window, no preview | 40 | 0 | 0 |
| Still window | 40 | 40 | 1 |
| One change to pixels, AX or both | 30 | 30 | 30 |
| Change and back without a notification | 10 | 0 | 10 |
| Random changes | 240 | 202 | 67 |
| Pixels change late in the read | 40 | 40 | 4 |
| Window moved, or sheet opened or replaced | 15 | 0 | 15 |
| Title bar buttons (separate run step) | 20 | 0 | 1 |

The late case proved less than its count suggests. 36 of its 40 changes landed
after the read had finished. The 4 that landed inside a read were all discarded.
The fixture now changes the window earlier, and the suite fails unless at least
15 of these reads are discarded. That version has not been run yet.

Not shown are 8 further AppShots: three around button presses and five of the
window with a sibling.

No AppShot claimed `verified` for a pair that never existed. 13 AppShots did
combine two states, and all were `unverified`: 5 with a sheet, 5 of a window
with an identical sibling, whose AX state was unavailable, and 3 during random
changes. The fixture counted two button presses, one for each accepted input.

| Read | p50 | p95 |
| --- | --- | --- |
| Without a preview | 62.8 ms | 72.3 ms |
| With a preview, `verified` | 135.5 ms | 146.6 ms |

The second row includes the 50 ms wait and the second screenshot. MCP and
JavaScript requests open no preview, so they do not pay for it.

Compared with 0.12.14 through the service socket, 120 alternating pairs had a
paired difference of -13.8 ms at p50 and -3.0 ms at p95. The host was busy, so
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
