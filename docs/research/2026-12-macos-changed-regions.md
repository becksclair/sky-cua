# Changed regions from the macOS window preview

`RegionPreview` turns a [window preview](2026-12-macos-window-preview.md) into
encoded image updates held in memory. The consumer names the revision it
holds and gets the cheapest update from there to the current frame. No public
tool or model route calls it yet. An update is an observation. It carries no
action ID, grants no input authority and never refreshes an AppShot.

The comparison, scaling and encoding live in `sky_cua_capture::regions` and
work on any BGRA rows. The macOS part only borrows the frame and fences
delivery.

## Interface

```rust
let mut preview = RegionPreview::new(backend.start_preview(scope, cancel).await?, Limits::model());
let update = preview.next(Request::Composite(held)).await?;
// Apply update.images(), then name update.revision() in the next request.
```

| Request | Answer | Use |
| --- | --- | --- |
| `Composite(held)` | `Unchanged`, `Patches` or `Full` | A display that pastes patches onto its last complete image |
| `Standalone(held)` | `Unchanged`, `Crop` or `Full` | A reader that sees each image alone, such as a model |
| `Thumbnail(held)` | `Unchanged` or `Thumbnail` | A small overview within 320 × 200 pixels |

Each image carries its area and the size of the whole source at the same
scale. `Region::observed_at` converts that into desktop points, including
negative origins. `Canvas` is the reference consumer. It refuses a patch
whose parent it does not hold.

- Pass `None` to ask for a complete image. An unknown revision, another
  share, a resize or a move also produces one.
- After a failed call, ask again with the same revision. After a lost update,
  do the same. The next answer covers everything since that revision.
- A crop extends standalone reading only. A composite request that names one
  gets a complete image. A thumbnail extends neither.
- In a composite request, name only a revision held as a complete image, as
  `Canvas::held` does. If a consumer names a crop and the resulting reset is
  lost, naming it again looks like delivery.
- A frame older than the named revision is refused as `Stale`.
- A terminal status ends the share. Clear the displayed image.

## Limits

- One subscriber per tracker and one encoder job at a time. An abandoned call
  keeps its copied pixels and the encoder slot until the current image is
  done. A single image cannot be interrupted.
- Between updates it keeps 64-bit keyed hashes of 32-pixel tiles for at most
  two revisions. It keeps no pixels, surface, encoded image or buffer pool.
- At most eight patches. Patches beyond 80% of the complete image become a
  complete image.
- Output uses the configured model image size, format and quality, 1440 × 900
  WebP at quality 85 by default. Nothing is enlarged. A standalone crop has at
  least 320 × 240 points of context and keeps native detail where it fits.
- At most 4 MiB encoded per update. A larger answer becomes a thumbnail, or
  fails if even that does not fit. Sources are limited to 16,777,216 pixels.
- An update older than 250 ms is discarded after encoding. So is one whose
  share paused, ended or lost its window in the meantime. The share's window
  check repeats every 200 ms, so a sheet that opens after the last check is
  caught by the next one.
- Only the shared window's pixels enter an update. Sky CUA's cursor, glow and
  any covering window are outside that stream.

WebP uses effort 0 here. The saved one-shot image keeps effort 4 and its
exact bytes, as does every non-Mac caller of `sky-cua-capture`.

## What it saves

Release build on an Apple M5 Max with 18 cores, macOS 27.2.1, one-minute load
between 9.5 and 10.5. Each row has 40 runs on a deterministic 1440 × 900 point
document. Values are wall time p50/p95 in ms. The numbers predate a fix to
how crops are tracked, which left comparing, scaling and encoding unchanged.

| Step | 1×, 1440 × 900 px | 2×, 2880 × 1800 px |
| --- | ---: | ---: |
| One-shot path: resize, encode at effort 4, write the file | 65.67/69.32 | 120.48/200.96 |
| Complete update: compare, copy, scale | 0.91/0.98 | 7.22/8.19 |
| Complete update: encode at effort 0 | 24.53/25.70 | 24.12/25.52 |
| Unchanged frame | 0.72/1.03 | 3.24/4.34 |

Encode time and size by change. Comparing and copying takes about 0.7 to 0.9 ms
at 1× and 3 to 3.5 ms at 2× on top, or 6.2 ms for the 2× scroll. A complete
image is 267 KB.

| Change | 1× patches | 1× crop or complete | 2× patches | 2× crop or complete |
| --- | --- | --- | --- | --- |
| Caret | 0.06 ms, 0.6 KB | 1.43 ms, 23 KB | 0.05 ms, 0.4 KB | 3.60 ms, 33 KB |
| One digit | 0.04 ms, 0.1 KB | 1.35 ms, 13 KB | 0.04 ms, 0.1 KB | 3.59 ms, 19 KB |
| One word | 0.09 ms, 0.5 KB | 1.24 ms, 12 KB | 0.10 ms, 0.5 KB | 3.45 ms, 17 KB |
| Animated block | 1.09 ms, 12 KB | 2.27 ms, 25 KB | 0.96 ms, 9 KB | 5.19 ms, 32 KB |
| Sheet | 1.09 ms, 9 KB | 2.28 ms, 48 KB | 0.95 ms, 7 KB | 5.37 ms, 50 KB |
| Sparse, five or six patches | 1.27 ms, 13 KB | 24.08 ms, 268 KB | 0.92 ms, 8 KB | 24.89 ms, 268 KB |
| Scroll | 20.83 ms, 234 KB | 24.53 ms, 267 KB | 20.44 ms, 234 KB | 24.12 ms, 267 KB |

One patch is cheaper than the complete image at every size measured, up to the
whole frame. Four patches need more bytes somewhere between 90% and 100% of
the pixels. Eight reach the complete image near 90%. At 80%, eight patches
take 21.35 ms and 245 KB against 22.15 ms and 267 KB. The limit is there
because the remaining saving is small and a complete image is also a reset.

## Choices

**Hashes instead of the last frame.** Comparing with a kept copy is faster,
0.12 against 0.73 ms at 1× and 0.51 against 2.97 ms at 2×. It would retain
5.2 or 20.7 MB of window content per subscriber. One set of hashes takes 10 or
41 KB. Keeping the native surface instead would occupy one of the stream's
four queue slots.

**Area average instead of Lanczos.** At 2× it takes 4.02 ms against 34.35 ms.
Pixel phase comes from the complete image, so a patch holds the same values
as that area of a complete render before encoding.

**Effort 0.** A complete image takes 21.62 ms against 59.23 ms at effort 4. It
is 18% larger, 267,282 against 227,366 bytes, at 41.34 against 41.14 dB.

**No Accelerate, VideoToolbox or Core Image.** Scaling a 2× frame and
converting it to RGB took 1.65, 0.83 and 1.23 ms on this host. Core Image used
0.26 ms of GPU time. The last two kept a 5.2 MB output buffer. They could
save three to four of about 31 ms on a complete 2× update and nothing on a
small one, where only the changed pixels are scaled. Accelerate also
samples a separately scaled patch differently: 1,014 of 46,080 channels
differed from the complete image, by up to 31 levels, enough to
show as a seam.

## Sky Box results

macOS 26.6.2 (25G83), one 1440 × 900 point window at 1×. Release nextest
archive `b6bf78508e2cbd16739ff22ecbc644a7f0c1756697ac588527e9e569fa5d2a0b`,
built from `a538f788`. Age runs from the frame's presentation to delivery.
Read covers the whole request, including the share's window checks. Times are
p50/p95 in ms.

| Change | Updates | Age | Read | Compare and copy | Encode | Median bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Caret | 55 | 37.07/72.55 | 29.58/42.08 | 0.73/1.82 | 0.11/0.19 | 506 |
| Word | 60 | 35.45/63.39 | 26.23/32.78 | 0.71/0.78 | 0.11/0.18 | 420 |
| 24-cell mark | 60 | 44.18/69.97 | 31.08/42.92 | 0.73/1.71 | 0.10/0.18 | 98 |
| Mark, whole window repainted | 60 | 46.39/95.98 | 44.82/61.71 | 0.90/1.25 | 0.12/0.17 | 98 |
| Sparse, four patches | 60 | 37.74/63.03 | 23.30/33.00 | 0.70/1.50 | 0.20/0.27 | 248 |
| Animated block | 60 | 35.33/68.49 | 29.04/37.54 | 0.75/1.04 | 1.12/1.31 | 12,260 |
| Scroll | 60 | 51.26/87.68 | 34.89/41.84 | 0.86/1.74 | 18.47/19.57 | 219,294 |
| Mark, every third update lost | 60 | 36.96/61.75 | 22.92/27.84 | 0.72/0.81 | 0.10/0.15 | 98 |
| Word, every third update lost | 60 | 28.64/63.01 | 22.03/28.97 | 0.70/1.54 | 0.11/0.12 | 436 |

The probe asked 1,316 times. It got 535 new updates, 728 repeats of a frame
it already held, 35 frames sent again after a loss and 18 misses. Seventeen
misses were `Stale` and one was `Idle`. Seventeen of the 18 were in the caret
trace, which reached its 12 second limit after 55 updates. The percentiles
cover delivered updates only. Every new update except one unchanged sparse
frame contained patches.

**Correctness.** After each trace the rebuilt image was compared with a
one-shot capture of the same window. The worst 32-pixel tile was 0.42 levels
further off than encoding that capture itself would be. The limit is 4. With
one image left out on purpose the same check reported 95.67. Whole-image PSNR
was 37.3 to 41.5 dB. The 40 lost updates left no error behind.

**Scope and writes.** A blue window covered part of the document on the
desktop and contributed no pixel to the update. The traces wrote no bytes to
files. One one-shot capture wrote 204,800 bytes as the control.

**Load.** The traces used 5% to 8% of one core, and scrolling 51%. Change
tracking held 20,880 bytes and the process footprint stayed near 35 MB.
These numbers exclude WindowServer and the fixture. GPU load is unknown. All
209 samples were empty because the guest's virtual GPU reports none. The
update path itself issues no GPU work.

**Ending a share.** Twenty withdrawals at different points of an update
delivered nothing late. A sheet and a resize each ended the share, and the
next share started with a complete image. A complete image, a crop and then a
composite request naming that crop gave another complete image.

**Image sizes.** Twenty live crops had a median of 29,526 bytes and ten
thumbnails 20,098 bytes. A first request has no base, so it always gets a
complete image and never a crop. The guest probe did not record the size of
that first image. On the host fixture it is 267,282 bytes.

**Dirty rectangles.** ScreenCaptureKit's hints missed no changed pixel in 173
transitions. Caret, word and animation contributed only 4, 6 and 14 of them.
The hints covered the whole window when it repainted, 98.9% for the sparse
change and 70.3% for scrolling, where 0.01% to 7.9% of the pixels changed.
The tracker does not use them.

This was the second complete pass. The first, before a fix to how crops are
tracked, had similar results. Three earlier development runs failed on probe
assumptions: sharing during the window's opening animation, comparing before
the last change was on screen, and expecting no update for a frame that had
been lost. High-density displays are covered only by the offline fixtures.

## Reproduction

Run `just verify-macos-smokes preview-regions` in the disposable Sky Box guest
and release the lease afterwards. It needs the guest's existing Screen
Recording and Accessibility grants. Keep its captures in private evidence.

For the host costs, run this on a quiet machine:

```bash
cargo nextest run --release -p sky-cua-capture --run-ignored only region_costs --no-capture
```

`scripts/macos_qa/RegionTransfer.swift` holds the Accelerate, VideoToolbox and
Core Image comparison.
