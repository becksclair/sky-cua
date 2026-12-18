# Windows UIA inspection and semantic actions

## Status

Shipped. Last verified: 2026-05-08 via release-plugin install plus
direct-installed-cache MCP smoke against Microsoft Edge and Sumwall
Browser; native UIA readback (`text`, `numeric_value`,
`supports_editable_text`) live-proven 2026-07-07 (see "Verification").
Capture-ladder upgrades and broader app-shell live smokes remain open
ExecPlans (see "Related").

## Summary

The Windows backend inspects real app-shell controls through Windows UI
Automation (UIA) and prefers semantic UIA pattern invocation over
SendInput where available. Browser-like apps such as Edge are driven
through native chrome controls (address bar, tab strip, menu buttons)
rather than as opaque rectangles. Windows Graphics Capture (WGC) is
attempted first for window and single-monitor screenshots, with GDI
(`PrintWindow` / `BitBlt`) preserved as the deterministic fallback and
explicit blank-frame diagnostics.

## Contract surface

Public model in `crates/sky-cua-platform/src/model.rs`:

- `SemanticBackendKind::Uia` — Windows backend reports `uia` when UIA
  inspection succeeded for the selected window.
- `CaptureBackendKind::WindowsWgc` (`windows_wgc`) / `CaptureBackendKind::WindowsGdi` (`windows_gdi`) — Windows Graphics Capture is attempted first for window and single-monitor targets, with GDI (`PrintWindow` / `BitBlt`) preserved as the deterministic fallback. `capture.backend` reports the primary lane and `capture.image_backend` reports the lane that supplied the frame.
- `InputBackendKind::SendInput` / `WindowsMessages` — physical input
  fallbacks; preserved for non-UIA paths.

MCP tool surface (unchanged): `list_apps`, `list_windows`,
`get_app_state`, plus the canonical semantic action set
`focus_element`, `activate_element`, `select_element`, `expand_element`,
`collapse_element`, `toggle_element`, and the physical-action set
`click`, `perform_secondary_action`, `scroll`, `drag`, `type_text`,
`press_key`, `set_value`. Tool schemas are stable across the Linux and
Windows backends.

## Behavior

`WindowsDesktopBackend::get_app_state` selects a top-level window
through Win32 enumeration, then attempts UIA collection for that HWND:

- If UIA succeeds, the backend flattens the UIA subtree into
  `ElementNode` values with stable roles, names, values, state flags,
  bounds, backend references, and semantic actions. `semantic_backend`
  reports `uia`.
- If UIA fails or returns no useful children, the top-level Win32
  fallback element is returned and a precise diagnostic is added.
  Top-level fallback elements expose screenshot-local bounds.

Action routing:

- Element-targeted actions first try the element's semantic backend
  reference. If the reference points to a UIA element with the needed
  pattern (e.g. `InvokePattern`, `ValuePattern`, `SelectionItemPattern`,
  `ExpandCollapsePattern`, `TogglePattern`), the backend invokes that
  pattern.
- If the pattern is unavailable, the backend resolves element bounds
  through the existing coordinate path and uses SendInput or window
  messages.
- Tool results report which lane was used.

Element readback:

- `ElementNode.text`, `.numeric_value`, and `.supports_editable_text` are
  populated per node from the cheapest available UIA source, mirroring the
  Linux AT-SPI reader's shape:
  - `supports_editable_text` reuses the existing ValuePattern-present /
    not-readonly / not-password predicate that already gates the
    `set_value` semantic action, so the flag and the action never drift.
  - `text` prefers an already-fetched `IUIAutomationValuePattern` string (no
    extra COM round trip) when the element has one; otherwise it probes
    `IUIAutomationTextPattern`'s `DocumentRange` for document/rich-edit
    controls without a `ValuePattern`. Password elements always report
    `text: None`.
  - `numeric_value` comes from `IUIAutomationRangeValuePattern`
    (`CurrentValue`/`CurrentMinimum`/`CurrentMaximum`); `minimum_increment`
    falls back to `0.0` when `CurrentSmallChange` is unimplemented by the
    provider, matching the Linux AT-SPI reader's "no defined increment"
    sentinel.
  - Text is capped at `MAX_UIA_TEXT_READBACK_CHARS` (4096 chars), mirroring
    the Linux AT-SPI reader's `MAX_TEXT_READBACK_CHARS`; `truncated` is set
    when the source exceeds the cap.
  - The top-level Win32 window fallback element (used only when UIA
    collection itself fails) has no pattern to read and always reports
    `text: None`, `numeric_value: None`, `supports_editable_text: false`.

Capture:

- Windows Graphics Capture (`windows_wgc`, via `IGraphicsCaptureItemInterop`
  and `Direct3D11CaptureFramePool::CreateFreeThreaded`) is attempted first
  for window and single-monitor targets. When WGC is unsupported, fails,
  times out, targets a multi-monitor virtual desktop, or returns a blank
  frame, the capture ladder falls back to the existing GDI (`windows_gdi`,
  `PrintWindow` / `BitBlt`) path for the exact same target and emits a
  `CaptureBackendDowngraded` diagnostic naming the target identity,
  supplying capture method, and attempted methods.
- Capture coordinates use the same observe-act contract as the rest of
  the plugin: model-visible action coordinates are screenshot / stream
  pixels, and the backend translates them through `capture.logical_rect`
  to desktop pixels only at the native input boundary.
- Blank-frame detection (`detect_blank_rgb_frame` in
  `crates/sky-cua-windows/src/capture_ladder.rs`) inspects tightly packed
  24-bit RGB pixels and classifies a frame as `black` when at least
  `99.5%` (995 per mille) of pixels are near-black (`R <= 8 && G <= 8 &&
  B <= 8`) or `white` when at least `99.5%` are near-white (`R >= 247 &&
  G >= 247 && B >= 247`). Uniform non-extreme colors (e.g., mid-gray) and
  empty or non-3-byte-aligned buffers are not flagged as blank.
- When all attempted lanes produce only blank frames (or one produces a
  blank frame and the other fails), both `get_app_state` and `screenshot`
  emit `CaptureFrameBlank` with structured `details` containing `kind`,
  `threshold=99.5%`, `target` (window HWND/title, display ID, or virtual
  desktop dimensions), `capture_method`, `attempted` (each lane and its
  outcome), and persisted `path`. If all lanes fail without pixels, the
  structured failure diagnostic and error report `target` and `attempted`.

## Source paths

- `crates/sky-cua-windows/src/backend.rs` — Win32 discovery, GDI
  fallback capture, UIA inspection wiring, semantic action routing,
  SendInput fallback
- `crates/sky-cua-windows/src/wgc.rs` — Windows Graphics Capture (WGC)
  and D3D11 staging readback
- `crates/sky-cua-windows/src/capture_ladder.rs` — capture ladder
  orchestration, blank-frame classification, target identity, and
  structured diagnostics
- `crates/sky-cua-windows/src/uia.rs` — UIA traversal and pattern
  invocation
- `crates/sky-cua-platform/src/model.rs` — `SemanticBackendKind::Uia`,
  capture / input backend kinds
- `crates/sky-cua-mcp/src/mcp_server.rs` — canonical semantic action
  tool definitions (cross-platform)
- `scripts/build_plugin.py` — Windows release bundle
- `install.py` / `scripts/deploy_plugin.py` - installs the bundle into the
  local Codex cache and (on Windows, which has no compat root) enables
  `sky-cua@local` directly

## Verification

Focused tests on a Windows host:

```powershell
cargo +nightly --config 'profile.dev.codegen-backend="llvm"' --config 'profile.test.codegen-backend="llvm"' test -p sky-cua-windows
cargo +nightly --config 'profile.dev.codegen-backend="llvm"' --config 'profile.test.codegen-backend="llvm"' test -p sky-cua-platform
cargo +nightly --config 'profile.dev.codegen-backend="llvm"' --config 'profile.test.codegen-backend="llvm"' test -p sky-cua-client
cargo +nightly --config 'profile.dev.codegen-backend="llvm"' --config 'profile.test.codegen-backend="llvm"' test -p sky-cua-mcp
cargo +nightly --config 'profile.dev.codegen-backend="llvm"' --config 'profile.test.codegen-backend="llvm"' test
cargo +nightly fmt --check
```

The `codegen-backend=llvm` overrides are required because the host
nightly defaults to cranelift on this Windows machine but the backend
crate is not cranelift-clean.

Python harness:

```powershell
uv run ruff format --check scripts
uv run ruff check scripts
uv run ty check scripts
uv run pytest
```

Bundle install plus direct installed-cache MCP smoke:

```powershell
python scripts\build_plugin.py
python install.py --mode bundle --agents codex --skip-build
```

Latest accepted live smoke evidence (per
`goals/windows-app-automation/progress.jsonl` 2026-05-08):

- Direct installed-cache MCP smoke listed `computer-use` tools, found
  Edge and Sumwall windows, exposed Edge UIA chrome controls, set the
  Edge address bar via `ValuePattern`, switched tabs and restored via
  UIA, and activated the Edge Settings menu button via the widened UIA
  click path.
- Sumwall Browser was observable but reported as minimized / off-screen
  with only a root UIA node and a blank GDI capture diagnostic.
- The semantic-primitive smoke proved
  `focus_element`/`activate_element`/`select_element` against Edge
  through Windows UI Automation.

Native UIA readback live proof (2026-07-07, commit `bc48635`, Windows
devbox, `cargo +nightly test -p sky-cua-windows` / `-p sky-cua-platform` /
`-p sky-cua-client` all green except one pre-existing, unrelated
`sky-cua-platform::config` path-separator test failure; `cargo +nightly fmt
--check` clean):

- Editable text (Notepad, UIA ValuePattern): seeded a known string through
  the backend's own `SetValue` action (`UIA ValuePattern.SetValue`, no
  window focus required) against the "Text Editor" element, then re-read
  `get_app_state`. Evidence:
  ```
  target_element idx=1 role=text name=Some("Text Editor") backend_ref=Some("uia:hwnd=0x500da;path=0")
  set_value_outcome success=true code=Completed message=Set the value through Windows UI Automation ValuePattern.
  AFTER idx=1 role=text name=Some("Text Editor") supports_editable_text=true text=Some(ElementTextReadback { character_count: 37, caret_offset: None, content: Some("sky-cua-uia-readback-proof-2026-07-07"), content_suppressed: false, truncated: false, selections: [] }) numeric_value=None
  ```
- RangeValue slider (Mouse Properties, Pointer Options tab, pointer-speed
  trackbar): live `get_app_state` dump against the real control panel.
  Evidence:
  ```
  idx=6 role=slider name=Some("Fast") supports_editable_text=false text=None numeric_value=Some(ElementNumericValueReadback { current: 50.0, minimum: 0.0, maximum: 100.0, minimum_increment: 10.0, text: None })
  idx=17 role=slider name=Some("Long") supports_editable_text=false text=None numeric_value=Some(ElementNumericValueReadback { current: 100.0, minimum: 0.0, maximum: 100.0, minimum_increment: 20.0, text: None })
  ```
- Method: an ephemeral devbox-only checkout
  (`C:\Users\bex\sky-cua-uia-readback-verify`) with two ephemeral
  `examples/` binaries (`uia_readback_dump.rs`,
  `uia_readback_seed_and_verify.rs`, neither committed to the repo) drove
  `WindowsDesktopBackend::get_app_state`/`execute_action` directly. Both
  fixtures required an interactive Windows session (UIA and window
  creation are session-local); the devbox's default SSH shell runs in the
  non-interactive Session 0 service session, so an RDP logon
  (`devbox-rdp`) plus a `schtasks /RU bex /IT` scheduled task were used to
  run the harness inside the real interactive session. A first attempt
  seeded Notepad's text via `SendKeys` from a scheduled task and got
  `text: None` back; independent verification (clipboard copy, Win32
  `GetWindowText`) showed the keystrokes never reached the window (a
  fixture-seeding artifact of the scheduled-task environment, not a UIA
  readback defect), so the harness was switched to seed through the
  backend's own `SetValue` action instead, which does not require window
  focus.

## Known limitations

- **Sumwall app-shell coverage is sparse.** When Sumwall is minimized or
  off-screen, only a root UIA node is returned and GDI capture is blank.
  The blank-frame diagnostic is honest, but a richer fallback (and a
  smoke harness that can launch Sumwall in a disposable profile with
  accessibility-friendly flags) is tracked in
  [`plans/windows_app_shell_smokes.md`](../../plans/windows_app_shell_smokes.md).
- **Live Edge WGC pixel verification is still pending.** The WGC-first
  capture ladder, GDI fallback, blank-frame detector contract, and
  deterministic cross-platform tests are implemented, but live pixel
  verification against a non-sensitive Microsoft Edge fixture on an
  interactive Windows desktop remains open in
  `becksclair/sky-cua#57` and [`plans/windows_capture_ladder.md`](../../plans/windows_capture_ladder.md).
- **Windows native overlay is deferred.** See
  [`docs/features/agent-cursor-overlay.md`](agent-cursor-overlay.md).

## Related

- Open ExecPlan: [`plans/windows_capture_ladder.md`](../../plans/windows_capture_ladder.md)
- Open ExecPlan: [`plans/windows_app_shell_smokes.md`](../../plans/windows_app_shell_smokes.md)
- Research: [`docs/research/2026-05-windows-uia-investigation.md`](../research/2026-05-windows-uia-investigation.md)
- ROADMAP entry: [`ROADMAP.md`](../../ROADMAP.md) under "Windows parity"
- Originating goal package retired: `goals/windows-app-automation/` (replaced by this doc and the two ExecPlans above)
