# Read-only macOS window preview

A trusted host starts a preview only after the user opts into continuous
sharing of one document. Pass its process generation, window ID and desktop
bounds to `MacosDesktopBackend::start_preview` with a fresh `CuaCancellation`.
Propagate withdrawal, takeover, pause and session loss into that signal.
Dropping the reader disconnects it. Await `stop()` for native shutdown.
There is no public subscription, automatic start, encoding or model delivery.

`read` borrows BGRA rows synchronously. Compute a result inside the callback
and publish it only on success. A cancellation or scope change during the
callback can still discard the result. Consumers that queue work must check
the generation and cancellation again before use. Frame sequence numbers
order samples within a share. A repeated idle sample retains its original
presentation time. On idle, keep the already displayed result only while
the share is authorized. An idle notification cannot extend pixel freshness.
Clear the display on loss of scope or cancellation. A static document may
supply just one complete frame until the next repaint. No sample grants
input authority or updates an AppShot.

## Limits and failure behavior

- Two streams per process, one reader per stream, four ScreenCaptureKit
  queue slots each, at most 30 fps and 16,777,216 pixels per frame.
  One replaceable frame plus one reader can survive a callback. The callback
  may briefly own a third buffer. A stalled reader retains its admission slot.
- After 250 ms a frame is stale. After five seconds without a read the
  subscription expires. A slow reader skips superseded frames.
- Starts require existing Screen Recording and Accessibility grants and an
  active console session. Exact single-window capture with child windows
  disabled requires macOS 14.2 or newer. An unsupported or unverified share
  produces no feed. There is no display fallback or cursor hide/show cycle.
- The worker compares the original AX root, checks ownership and geometry,
  and rejects modal, blocked and attached windows. It checks at startup,
  around reads and every 200 ms between reads. Losing the on-screen window,
  changing the frame, or receiving a terminal stream status ends the share.
  A restart needs a new opt-in. The existing one-shot route is separate.
- A busy AX lane pauses delivery. Only the read-only inspection can retry.
  The worker keeps one probe outstanding, checks scope every 300 ms while
  waiting and rejects every presentation from before revalidation. A second
  root check must succeed before the reader can borrow pixels. Two probes
  may be queued or running per process lane. Cancelled probes count toward
  that limit until dequeued or dropped. Ordinary actions use no probe slots.

## Reproduction

Run `just verify-macos-smokes preview` in the disposable Sky Box guest and
release the lease after the batch. The guest needs its existing Screen
Recording and Accessibility grants. The test compares direct one-shot
capture with the stream, without image encoding or IPC. It reads a changing
20 Hz checksum marker and tests for an overlapping blue window and the
agent cursor. Desktop captures establish that both were visible. Keep the
captures and probe logs in private Sky Box evidence.

The long probe retains a real Accessibility button reference while a slow
reader skips frames. The fixture logs presses independently. A separate
service test backend counts dispatches for a current AppShot and a pair of
consecutive drag endpoints. That count measures authorization, not a physical
drag. Check for exactly one press and stale refusal after window withdrawal.

## Sky Box results

macOS 26.6.2 (25G83), 1440 × 900 points at 1×. Debug nextest archive
`ae4d9648d07a78c2e0ef089bab7832bcf809c298ba1e39635cf6f558acbfea6a`.
The guest already had Accessibility, Screen Recording and event posting
access. This exercised the native backend and test service binary. Installed
delivery is separate.

| Guest measurement | Samples | p50 ms | p95 ms |
| --- | ---: | ---: | ---: |
| Direct one-shot window capture | 24 | 23.99 | 52.02 |
| Start through first usable read | 10 | 121.03 | 241.68 |
| Frame age at inspection | 60 | 25.83 | 62.61 |
| Read through final validation | 60 | 33.51 | 42.48 |
| Initial validation and pixel lock | 60 | 16.64 | 22.09 |
| Pixel inspection | 60 | 0.21 | 0.28 |
| Unlock and final validation | 60 | 15.01 | 23.49 |

These are nearest-rank percentiles. The preview had a higher median read
cost and lower p95 in this run. The two ownership checks accounted for most
of the cost. The one-shot baseline uses the existing capture cache and does
not perform the preview's AX checks. Process CPU per read was 1.47 ms for
direct capture and 3.77 ms for preview including startup. RSS was 17.61 MiB
before capture, 21.16 after direct capture, 23.78 during preview and 22.61
after shutdown. These numbers exclude WindowServer and the fixture. The
one-shot loop dropped each result before the next request. The stream
peaked at three retained buffer handles, including the callback, and
returned both admission permits. The probe did not measure OS pool memory.

All 60 preview samples decoded correctly with 59 marker changes. Three
desktop strips taken during capture showed the cover, cursor and glow.
The stream delivered the underlying green stage at the cover and cursor
positions. The slow-reader probe recorded 2,007 accepted frames, 188
successful reads and 1,818 drops. It sampled the counters while the stream
was still running.

After a 650 ms pause in the app, the original AX reference produced exactly
one recorded press. A subsequent preview read and a fresh AX observation
succeeded. Withdrawal invalidated the old reference.

A separate 650 ms hold on the AX lane reproduced a false loss of ownership
before the fix. With the fix, the same generation returned a fresh frame
after 789 ms. A sheet opening during the hold blocked delivery. Cancelling
an outstanding read returned `Revoked` without borrowing pixels. Both ordered
stop and reader drop released the stream permits while the AX lane was still
held. A static window supplied its frozen checksum on a new subscription.

The suite also exercised resize and restore, sheet presentation and dismissal,
restart, cancellation during a borrow, idle expiry, subscriber limits and
disconnect. Locked sessions and permission loss were injected in tests.
The run did not change TCC grants, switch Spaces, minimize the window or
lock the guest. The missing-window case used an ordered-out window.
High-density displays remain unverified.
