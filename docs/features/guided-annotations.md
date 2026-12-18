# Guided pointing and persistent annotations

Guided pointing and persistent visual annotations for `sky-cua-overlay-host`
([issue #180](https://github.com/becksclair/sky-cua/issues/180)). Lets an
operator highlight a control or region, draw an arrow or short path, place an
inert instruction label, or mark a target while an approval/policy decision is
pending — without activating, taking focus, blocking input, or authorizing any
click.

## Design guarantees

- **Guide-only, never an input path.** Every guidance command lives under
  `GuidanceCommand` (`OverlayHostMessageKind::Guidance`), carries zero input,
  focus, or sleep-prevention actions, and uses structural authority markers
  (`GuidanceAuthority::GuideOnly` or
  `GuidanceAuthority::PendingDecisionFeedbackOnly`).
- **Separate from action click pulses.** Ordinary action cursor state
  (`SetCursor`) and one-shot click/drag pulses (`AnimateGesture`) remain
  independent of durable guidance marks. Guide-only marks never enable the
  agent-in-control edge glow (`glow_active`) and never hide the user's system
  pointer.
- **Nonactivating, click-through, #132 capture exclusion, and #41 stacking.**
  Reuses `crates/sky-cua-overlay-host` (`macos_panel.rs` + `surface_host.rs`):
  borderless `NonactivatingPanel` with `NSApplicationActivationPolicy::Prohibited`,
  `ignoresMouseEvents = true`, `NSWindowSharingType::None` on verified macOS
  27+, capture-barrier hiding (`Hide` with `sequence`) on earlier systems, and
  window-relative stacking above the target window (respecting covers, siblings,
  sheets, menus, full-screen Spaces, and multi-display visibility).
- **Non-blocking under a stalled renderer.** On `macos_panel`, `Guidance`
  messages update `GuidanceStore` synchronously in microseconds and defer GPU
  presentation to the next frame tick, so a stalled Metal drawable acquire can
  never delay input dispatch, stop requests, or clear commands.

## Typed marks and bounds

| Mark kind | Geometry | Notes |
| --- | --- | --- |
| `point` | `position`, optional `radius_px` (`2..=64`) | Crisp cyan center pin + ring |
| `halo` | `center`, `radius_px` (`4..=240`) | Anti-aliased ring; pulses unless reduced-motion is enabled |
| `rectangle` | `bounds`, optional `corner_radius_px` (`0..=48`) | Rounded highlight frame + translucent interior tint |
| `arrow` | `from`, `to` | Oriented shaft capsule + triangle arrowhead |
| `label` | `position`, inert `text` | Sanitized single-line plain text rendered via an embedded 5x7 ASCII bitmap atlas (no OS font/HTML/WebView surface) |
| `ink_stroke` | `points` (`2..=32`), optional `width_px` (`1..=24`) | Short polyline path with round joins |
| `pending_decision` | `bounds`, `decision_id`, optional inert `action_hint` | Distinct amber/gold dashed + corner-bracketed frame (`PendingDecisionFeedbackOnly`), never implying execution |

### Enforced limits (`crates/sky-cua-platform/src/model/guidance.rs`)

- **Active marks:** max `32` (`GUIDANCE_MAX_MARKS`)
- **Label / hint text:** max `160` raw bytes / `120` chars; ANSI CSI escapes,
  ASCII/C1 controls, and Unicode bidi overrides are stripped; HTML/markup stays
  literal inert text
- **Ink stroke points:** `2..=32` (`GUIDANCE_MAX_STROKE_POINTS`)
- **Store memory budget:** max `64 KiB` (`GUIDANCE_MAX_TOTAL_MEMORY_BYTES`)
- **Lifetime (TTL):** default `15 s`, clamped to `[100 ms, 60 s]` (`30 s` max
  for `pending_decision`)
- **Per-session update rate:** max `30` upserts/second (`RemoveMark`,
  `ClearSession`, `ClearAll`, and `Invalidate` are never rate-limited)
- **Per-frame paint cost:** max `256` cost units (`GUIDANCE_MAX_PAINT_COST_UNITS`)
  and max `512` instanced GPU quads (`MAX_GUIDANCE_PRIMITIVES`), each bounded to
  its tight quad (`O(mark area)` pixel fill)

## Scope, anchoring, and presentation-time validation

Every mark is scoped to `(session_id, generation, target, screen)`:

- **Cross-session isolation:** A foreign session attempting to overwrite,
  remove, clear, or resolve another session's mark is refused with
  `GuidanceForeignSessionRejected`.
- **Monotonic generation:** Older generations are rejected
  (`GuidanceStaleGeneration`); advancing a session's generation supersedes its
  older-generation marks.
- **Anchoring:** Prefers `GuidanceAnchor::TargetRelative` (re-anchoring only
  when live target bounds and revision are proved current). Pixel-only regions
  require explicit `GuidanceCoordinateUnit` and a finite positive
  `GuidancePixelTransform`.
- **Automatic invalidation / hiding:** Marks are hidden or removed on
  ambiguity, target move without a reliable transform, owner PID change
  (never retaining a stale mark over a different app), inactive Space, screen
  lock (`CGSSessionScreenIsLocked`), permission loss, session stop, disconnect,
  target disappearance, TTL expiry, or pending-decision resolution (`approved`,
  `refused`, `stopped`, `superseded`, `target_stale`).
- **Capture-exclusion fallback (#132):** `require_capture_exclusion` defaults
  to `true` (fail-closed), automatically hiding marks on hosts where
  `capture_exclusion` is unverified (`CaptureExclusionUnsupported`). On hosts
  relying on capture barriers (`!capture_exclusion`), `OverlayController` issues
  sequence-bearing `Hide`/`Show` barriers around model captures even in
  guide-only mode (when the agent cursor is hidden), without unhiding the
  cursor on restore.
- **Reduced motion & idle cost:** Enabling `SetReducedMotion { enabled: true }`
  (or per-mark `reduced_motion: true`) freezes `halo` and `pending_decision`
  animation so static frames render bit-identically and the host drops to
  `IDLE_TICK_INTERVAL` (100 ms) once presented. While static marks remain
  active, the 100 ms idle tick re-validates live window-server, Space,
  owner-PID, lock-screen, and stacking state with zero GPU draws when steady,
  redrawing or hiding immediately on change.

## Pending-decision feedback

When an action waits on approval or policy:

1. Publish a `pending_decision` mark with `decision_id` on the target bounds.
2. Time to first paint is recorded separately (`last_pending_decision_first_paint_us`
   and per-mark `first_paint_us`) from any action execution/effect.
3. On refusal, stop, superseding, or target staleness, send
   `GuidanceCommand::Invalidate { event: GuidanceInvalidationEvent::DecisionResolved { .. } }`
   (or target/session invalidation) to remove it immediately with zero residual
   pixels.

## Public surfaces (`mac.guidance.v1`)

macOS services with an enabled overlay host advertise `mac.guidance.v1`
independently of every input/mutation grant in `health.capabilities`:

- **Service IPC (`mac_guidance`):** `open` mints an isolated `(session_id,
  caller_token)` pair; `upsert`, `remove`, `pending_decision`,
  `resolve_decision`, `clear_session`, `clear_all`, `status`, and `close`
  enforce token ownership, namespace mark IDs per session, bypass the desktop
  lane, never hold session presence, bound overlay-host round trips, and return
  presentation/clear timing (`first_paint_us`, `clear_us`, `presented`).
- **CLI:** `sky-cua-client mac-guidance <open|status|upsert|remove|pending-decision|resolve-decision|clear-session|clear-all|close>`
- **MCP (macOS-only):** `desktop_guidance` (non-destructive, negotiates only
  `mac.guidance.v1`; Linux and Windows MCP surfaces are unchanged)
- **JS (`@heliasar/sky-cua`):** `const guide = await sky.openGuidance()`,
  exposing `upsert`, `remove`, `pendingDecision`, `resolveDecision`,
  `clearSession`, `clearAll`, `status`, and `close` (fails with an explicit
  unsupported-capability error on older daemons without `mac.guidance.v1`).

## Guide-only example (no execution grant)

`crates/sky-cua-overlay-host/examples/guide_only.rs` demonstrates a complete
teaching + pending-decision flow with zero input or daemon execution imports:

```bash
# Headless dry-run against NoopOverlayBackend
cargo run -p sky-cua-overlay-host --example guide_only

# Against a running overlay host socket
cargo run -p sky-cua-overlay-host --example guide_only -- --socket /path/to/agent-cursor.sock
```

## Source paths

- `crates/sky-cua-platform/src/model/guidance.rs` and `guidance_service.rs` —
  additive guidance model, bounds, capabilities, status, inert text sanitizer,
  and public `mac_guidance` RPC contract
- `crates/sky-cua-service/src/daemon/guidance.rs` and `overlay/guidance.rs` —
  token-owned guidance sessions, non-blocking overlay-host dispatch, and
  presentation/clear timing
- `crates/sky-cua-client/src/operator_cli.rs` and `service_launcher.rs` —
  `sky-cua-client mac-guidance` CLI and capability-negotiated client call
- `crates/sky-cua-mcp/src/mcp_tools/guidance.rs` — macOS-only
  `desktop_guidance` MCP tool
- `packages/sky-cua-js/src/targets/mac.ts` — `sky.openGuidance()` JS facade
- `crates/sky-cua-overlay-host/src/guidance/store.rs` — scoped store, rate
  limiter, presentation validator, and latency tracking
- `crates/sky-cua-overlay-host/src/guidance/primitives.rs` — output-local GPU
  primitive builder and embedded 5x7 ASCII bitmap glyph atlas
- `crates/sky-cua-overlay-host/src/renderer/guidance_shader.rs` — instanced WGSL
  guidance shader and GPU resource management
- `crates/sky-cua-overlay-host/src/surface_host.rs` — non-blocking guidance
  dispatch, capture-barrier hiding, stacking sync, and idle pacing
- `crates/sky-cua-overlay-host/src/macos_panel.rs` and `macos_panel/display.rs`
  — screen ID, lock-screen detection, and live window-server target inspection
- `crates/sky-cua-overlay-host/examples/guide_only.rs` — guide-only example

## Verification

Headless, unit, transport, and Metal offscreen WGPU checks run on macOS
(`aarch64-apple-darwin`):

- `cargo fmt --check`, `just verify-rust`, and plain
  `cargo test -p sky-cua-overlay-host --lib`
- Every typed mark (`point`, `halo`, `rectangle`, `arrow`, `label`,
  `ink_stroke`, `pending_decision`) rendered through the production WGSL
  `GUIDANCE_SHADER` on a real Metal adapter at `1x` and `2x` scale, verifying
  distinct palettes (guide cyan vs pending-decision amber), reduced-motion
  pixel stability, and `0` residual pixels after expiry/clear.
- Measured Metal offscreen latency (15 samples): first-paint `p50 2.53 ms`
  (`2526 us`), `p95 2.68 ms` (`2682 us`); clear `p50 2.35 ms` (`2346 us`),
  `p95 2.51 ms` (`2513 us`); residual pixels `0`.
- Stalled-renderer proof on `OverlaySurfaceHost` with an in-flight
  `AcquireWorker`: rapid upserts, `SessionStopped`, and `ClearAll` return in
  under `50 ms` total without blocking on Metal drawable acquisition, and idle
  cadence returns to `IDLE_TICK_INTERVAL` (`100 ms`).
- Live Sky Box macOS 26.6.2 guest (`just verify-macos-smokes overlay`): all 25
  stacking phases passed (`overlay_stacking: PASS`, `order_calls_after_settle=0`
  across cover, sheet, child, sibling, target-raised, minimize/restore,
  full-screen, off-Space, closed, and recovery, plus clipped/exposed pixel check
  and sequence-bearing capture barrier hide).
- **Scope note:** Whole-display physical scanout / `tart --vnc-experimental`
  capture-exclusion witness (`scripts/macos_qa/exclusion.py` + `scanout.py`) and
  physical two-display cable checks were not executed for guidance marks in this
  run and require a dedicated live scanout witness or physical macOS display.
