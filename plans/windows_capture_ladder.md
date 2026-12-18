# Windows capture ladder (WGC / DXGI before GDI)

This ExecPlan is a living document. Keep `Progress`, `Surprises &
Discoveries`, `Decision Log`, and `Outcomes & Retrospective` current as
work proceeds.

## Purpose / Big Picture

After this work, the Windows backend has a stronger capture lane for
browser-like GPU windows than the current GDI-only path. The agent will
get reliable pixels for Microsoft Edge and other Chromium-based shells
without silently accepting black screenshots. Capture metadata reports
which backend produced each image, so blank or protected frames are
diagnosable rather than mysterious.

## Progress

- [x] (2026-05-08) Established that GDI / `PrintWindow` returns black
  images for Edge while keyboard input still works and window titles
  change. Added a blank-frame diagnostic so the failure is visible
  through `get_app_state` instead of silent.
- [x] (2026-12-18) Chose Windows Graphics Capture (WGC) via
  `IGraphicsCaptureItemInterop` (`CreateForWindow` / `CreateForMonitor`)
  and `Direct3D11CaptureFramePool::CreateFreeThreaded` as the primary
  Windows capture lane.
- [x] (2026-12-18) Implemented WGC (`crates/sky-cua-windows/src/wgc.rs`)
  ahead of GDI (`PrintWindow` / `BitBlt`) in the shared capture ladder
  (`crates/sky-cua-windows/src/capture_ladder.rs`), preserving GDI as the
  deterministic fallback and extending `CaptureBackendKind` with
  `WindowsWgc` (`windows_wgc`).
- [x] (2026-12-18) Wired `capture.image_backend` and structured
  `CaptureBackendDowngraded` / `CaptureFrameBlank` diagnostics (carrying
  target identity, supplying capture method, attempted methods, blank
  classification, and persisted screenshot path) for both `get_app_state`
  and `screenshot`, backed by cross-platform deterministic ladder tests.
- [ ] Run a live interactive Windows desktop smoke against a non-sensitive
  Microsoft Edge fixture that compares captured pixels against known
  visible content (or records the structured diagnostic).

## Surprises & Discoveries

- The blank-frame diagnostic landed in the first Windows UIA milestone
  but the underlying capture limitation was not addressed. See
  `docs/research/2026-05-windows-uia-investigation.md` for the original
  investigation.
- `detect_blank_rgb_frame` classifies a tightly packed 24-bit RGB frame
  as blank when at least `99.5%` (995 per mille) of pixels are near-black
  (`R <= 8 && G <= 8 && B <= 8`) or near-white (`R >= 247 && G >= 247 &&
  B >= 247`). Uniform non-extreme colors (such as mid-gray) and empty or
  non-3-byte-aligned buffers are intentionally not classified as blank.

## Decision Log

- Decision: Capture upgrades are scoped to a separate ExecPlan from UIA
  inspection and semantic actions.
  Rationale: better pixels without UIA is still partial; UIA without
  better pixels still misses the Edge case. Splitting the work avoids
  bundling unrelated risk in one slice.
  Date/Author: 2026-05-17 / Codex (extracted from the original goal
  package).
- Decision: Use Windows Graphics Capture (WGC) via the typed `windows`
  crate (`0.62.2`) ahead of GDI, rather than DXGI Desktop Duplication or
  `windows-sys`.
  Rationale: WGC natively targets individual HWNDs (`CreateForWindow`) as
  well as single monitors (`CreateForMonitor`) and runs free-threaded
  (`Direct3D11CaptureFramePool::CreateFreeThreaded`) without a UI message
  pump, whereas DXGI Desktop Duplication only captures whole monitor
  outputs and `windows-sys` does not expose WinRT/WGC interop bindings.
  Virtual-desktop (multi-monitor) captures and any WGC error or blank
  frame fall back deterministically to the existing GDI path.
  Date/Author: 2026-12-18 / Kate.

## Outcomes & Retrospective

Code, deterministic ladder tests, and blank-frame diagnostic contract
landed; live interactive Windows Edge pixel verification remains open in
`becksclair/sky-cua#57`:

- Primary lane selected: `CaptureBackendKind::WindowsWgc` (`windows_wgc`)
  in `crates/sky-cua-windows/src/wgc.rs`.
- Fallback lane preserved unchanged: `CaptureBackendKind::WindowsGdi`
  (`windows_gdi`, `PrintWindow` for HWNDs and `BitBlt` for displays and
  virtual desktop).
- Remaining live check: verify a non-sensitive Edge fixture on a real
  interactive Windows desktop and confirm visible pixels against the
  fixture content.

## Context and Orientation

The Windows backend lives in `crates/sky-cua-windows/src/backend.rs`. It
already records screenshot pixel metadata in `CaptureInfo`, maps stream
pixels back to desktop coordinates in `stream_to_desktop_point`, and
emits the blank-frame diagnostic added during the UIA work. The blank-
frame check looks for low-variance frames; the diagnostic carries the
HWND and capture lane so an operator can see exactly which lane went
black.

Existing capture metadata fields: `capture.backend`,
`capture.image_backend`, `capture.pixel_size`, `capture.logical_rect`.
The split between `backend` (selected primary lane) and `image_backend`
(actual lane that produced the image) already exists; this work adds a
new value to the second field.

Open question from the original goal package's `blockers.md`: whether
the `windows-sys` crate is enough for WGC / DXGI traversal or whether a
typed `windows` crate dependency is justified. Investigate at
implementation time; record the conclusion in the Decision Log here.

## Plan of Work

1. Investigate WGC vs DXGI Desktop Duplication on the available Windows
   host. Choose the path that produces non-black pixels for Edge with
   the smallest per-call overhead.
2. Implement the selected lane in a new module under
   `crates/sky-cua-windows/src/`. Keep the dependency footprint small;
   pull in `windows` crate features only as needed and explicitly.
3. Update the Windows backend to try the new lane first when
   conditions permit, falling back to GDI / `PrintWindow` and finally
   to the blank-frame diagnostic.
4. Update `capture.image_backend` reporting to include the new lane
   value.
5. Add a host-only smoke (`scripts/live_windows_capture_smoke.py` or
   similar) that captures Edge through the new lane, asserts the
   resulting image is not blank, and records the artifact.

## Validation and Acceptance

- `cargo +nightly fmt --check`
- `cargo +nightly --config 'profile.dev.codegen-backend="llvm"' --config 'profile.test.codegen-backend="llvm"' test -p sky-cua-windows`
- `cargo +nightly --config 'profile.dev.codegen-backend="llvm"' --config 'profile.test.codegen-backend="llvm"' test`
- A live Windows smoke captures a non-black Edge frame through the new
  lane, with the artifact path recorded.
- Existing GDI fallback behavior remains unchanged for non-browser apps.

## Idempotence and Recovery

The change is additive: the new lane sits in front of GDI, not in
place of it. If the new lane fails to produce a frame, the backend
falls through to the existing path. Reverting is a single-file unwire.

## Interfaces and Dependencies

- `crates/sky-cua-platform/src/model.rs` — extend
  `CaptureBackendKind` with the new lane name.
- `crates/sky-cua-windows/Cargo.toml` — pull in only the `windows`
  crate features needed.
- `Cargo.toml` (workspace) — coordinate any new dependency through
  workspace-managed versions per the universal conventions.

## Revision Notes

- 2026-05-17 / Codex: Extracted from `goals/windows-app-automation/`
  (Plan slice 3, "Improve capture diagnostics and ladder") during the
  documentation cleanup. The blank-frame diagnostic part of that slice
  shipped with the UIA milestone and is now in
  `docs/features/windows-uia-automation.md`. This plan covers only the
  capture-lane upgrade.
