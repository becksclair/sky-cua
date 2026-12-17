# Display-aware preview routing and expiring secondary thumbnails on macOS

`PreviewRouter` routes continuous preview bandwidth to at most one explicitly
shared active target while offering an inexpensive, short-lived locator
thumbnail on demand for another explicitly shared display. Window-only shares
stay strictly window-only even when a window moves across displays or straddles
a display boundary.

Panel ordering remains with #41, capture exclusion with #132, one-shot AppShot
publication with #173, and changed-region encoding with #175
(`sky_cua_capture::regions`). Coordination with #173 and the session owner runs
through `GenerationChangeEvent` and `GenerationConsumer`.

## When to use a secondary locator thumbnail vs a fresh primary observation

| Need | Use | Why |
| --- | --- | --- |
| Check whether an explicitly shared secondary display currently holds a window, dialog, or activity of interest before switching focus | On-demand `SecondaryLocatorThumbnail` (`request_secondary_thumbnail`) | Bounded to at most `320 × 200` pixels and `128 KiB`, rate-limited (`>= 500 ms`), short-lived (`<= 1.5 s` default, hard cap `2 s`), retains no standing capture stream or tile-hash baseline, and never switches the active target |
| Monitor continuous visual progress on the active explicitly shared target | `PreviewRouter::poll_primary_update` (`RoutedUpdate`, read-only) | Reuses #175 `Regions` patches/crops within `1440 × 900` / `4 MiB`, downshifts to `2 fps` after `1 s` idle, expires after `5 s` without a reader, and discards frames older than `250 ms` |
| Dispatch any click, drag, scroll, or key input | Fresh full-resolution primary observation (`ViewKind::FullResolutionObservation`) + explicit target hit test (`TargetHitTester`) | Required after every generation change, display switch, move, resize, scale/rotation change, Space switch, lock/wake, or secondary thumbnail inspection |

### Hard rules on locator thumbnails and small images

- **Never grants authority.** A `SecondaryLocatorThumbnail` carries
  `PreviewAuthority::LocatorOnly`. `PreviewRouter::validate_dispatch` refuses
  both live (`SecondaryThumbnailRequiresFreshObservation`) and expired
  (`ExpiredSecondaryThumbnail`) thumbnails, as well as `PreviewStreamUpdate`
  and any `is_small_image` coordinate.
- **Never silently switches target.** Requesting a secondary thumbnail leaves
  `active_target` unchanged. Moving the full-rate preview budget to another
  shared display requires an explicit `switch_active_target(share_id)` call,
  which stops and purges the prior target and publishes a new mapping
  generation.
- **Never captures unshared displays.** Displays without an explicit authorized
  share are refused with `RoutingError::UnsharedDisplay` and perform zero
  captures.

## Tracked state and identity

`sky_cua_macos_core::display_topology` tracks:

- **Display identity (`DisplayIdentity`)**: `cg_display_id`, persistent
  ColorSync UUID (`CGDisplayCreateUUIDFromDisplayID`), `vendor`, `model`,
  `serial`, `unit`, and `builtin`. Reattached devices match only on UUID,
  built-in identity, or a non-zero `(vendor, model, serial)` triple — never by
  list index, resolution, or display name alone. Unserialized external displays
  without UUID resolve to `DeviceMatch::Unverifiable` and are refused.
- **Topology & geometry (`DisplayDescriptor`, `BoundaryProjection`)**: active
  mode ID, refresh rate, pixel dimensions, backing scale, canonical rotation
  (`0/90/180/270°`), logical origin (preserving negative origins for displays
  left of or above primary), mirroring, sleep/online/active flags, and exact
  partial-window crops on both sides of a display boundary (honoring
  `separate_spaces` visibility clipping).
- **Session, Spaces, window, and consent state**: `SpaceState`,
  `TrackedWindowState` (process incarnation `pid` + `started_at_micros`, frame,
  on-screen state, attached sheets/popovers/modals), lock state
  (`console::ready()`), and monotonic `ConsentTracker` generation.
- **Native notifications (`preview::watcher::SystemChangeWatcher`)**: attaches
  a keepalive `CFRunLoopSource` (sleeping in the kernel without busy-spinning),
  registers a single process-wide CoreGraphics reconfiguration callback backed
  by a `Weak<CallbackSink>` registry (preventing raw-pointer use-after-free on
  teardown), and installs panic-safe RAII observers for
  `NSApplicationDidChangeScreenParametersNotification`, `NSWorkspace` Space,
  session active/resign, screen/system sleep/wake, and app terminate/hide/unhide
  notifications, plus distributed screen lock/unlock notifications. Because
  macOS delivers WindowServer/AppKit notifications on the process's main run
  loop, headless daemons without a pumped main run loop must also call
  `enumerate_live_topology` synchronously on reads and ticks (matching
  `displays.rs` and `console.rs`). Every signal triggers live re-enumeration
  rather than trusting notification payloads.

## Invalidation, purge, and #132 / #41 contracts

- Any mapping, Space, window-frame, attachment, process-lifetime, lock, consent,
  target-switch, or share-revocation transition publishes a monotonic
  `GenerationChangeEvent` to all registered `GenerationConsumer` listeners and
  async subscribers and synchronizes active stream producers' generation.
- On loss of authority, revocation, or lock, the affected share immediately
  stops its stream, purges held raw frames, clears `Regions` tile baselines,
  drops cached thumbnails, and increments its `encode_fence` so queued/in-flight
  encodes abort without publishing. Non-blocking `Popover` attachments purge
  stale buffers and bump generation while keeping the live window stream
  running. Unlock/wake never silently resumes; callers must complete
  `revalidate_after_wake` (which keeps `needs_wake_revalidation` set if stream
  restart fails).
- `validate_dispatch` enforces router-owned bounds, full-resolution pixel
  dimensions, capped `max_frame_age`, non-future timestamps, `expires_at`, and
  exact owner/window/display identity rather than trusting caller-supplied
  fields on `ObservationTicket`.
- Revoking one share stops and purges only that share while leaving other live
  authorized shares operational.
- Respecting #132 and #41, `OverlayObservationState` marks unprobed captures as
  `UnknownFromWindowCapture`, `UnknownFromCaptureExcludedDisplay`, or
  `UnknownFromDisplayCapture` — none of which can infer scanout overlay absence
  (`proves_scanout_absence() == false`). Only an explicit #41
  `ScanoutOverlayProbe` confirming `visible_in_scanout: false` produces
  `IndependentlyObserved` with `proves_scanout_absence() == true`.

## Verification summary

### Synthetic multi-display matrix (`just verify-rust`)

Covered deterministically in `sky_cua_macos_core::display_topology::tests`,
`sky_cua_macos::capture::preview::watcher::tests`, and
`sky_cua_macos::capture::preview::routing::tests`:

- 2× primary (`1440×900` @ 2×) + 1× external left (`-1920, 0`, `1920×1080` @ 1×)
  with distinct decoded WebP pixel marks per output and zero cross-display leak.
- Swapped primary, reversed travel across the negative-origin seam, and
  boundary spanning under both shared Spaces and separate Spaces clipping.
- Resolution/mode/scale change, 90° rotation change, single-display fallback,
  same-device reconnect with a new `CGDirectDisplayID`, and rejection of an
  unserialized impostor sharing list index, resolution, and name.
- Space switches (display and window shares), app lifetime PID reuse, lock/wake
  with queued-encode cancellation and mandatory wake revalidation, and consent
  revoke + re-grant.
- Revoking one share while another remains live, zero orphan streams on stop,
  zero capture/action on an unshared third display, cover/sibling/sheet refusal,
  live + expired secondary thumbnail refusal, and #132/#41 overlay contract.

### Synthetic 3-display benchmark vs all-outputs control

Measured in `synthetic_routed_vs_all_outputs_control_benchmark` (debug test
profile on Apple Silicon, 3 synthetic displays: 2× primary, 1× shared left,
1× unshared right, real `sky_cua_capture::regions` tile hashing and WebP
encoding on a strictly monotonic synthetic clock). Frame age and wake latency
below are synthetic-clock test inputs verified against the router's freshness
and wake-accounting paths, whereas encodes, bytes, and thread CPU are real
measurements of the in-memory `Regions` workload:

| Metric | Routed (1 active + idle downshift + 2 secondary thumbnails) | All-outputs control (3 outputs full rate) |
| --- | ---: | ---: |
| Encodes performed (measured) | 15 | 72 |
| Encoded bytes (measured) | 3,102 B | 11,462 B |
| Retained bytes (measured) | 925,794 B | 2,776,320 B |
| Max active-frame age (synthetic clock input) | 12 ms (`<= 250 ms` cap) | — |
| Wake latency from 2 fps idle (synthetic clock input) | 16 ms | — |
| Thread CPU time (measured) | 60.10 ms | 305.58 ms |
| Captures on unshared display 3 (measured) | 0 | 24 |

### Sky Box guest verification

Ran `just verify-macos-smokes display-recovery` in disposable Tart guest
`sky-box-4a717aa25296430d813a581560664b8d` (single `1440×900` @ 1× virtual
display) and released the lease immediately afterward:

- Passed (`exit_code: 0`, `target: 5`, `decoy: 0`, `panels: []`): window move
  with red decoy guard, `SnapshotStale` refusal, fresh click hit-test delivery,
  queued click `Cancelled` on busy AX lane, and clean teardown.

### Remaining physical multi-display hardware verification

The single-display Sky Box guest cannot attach a real second physical display,
toggle mixed 2×/1× physical backing scales, trigger real hardware hot-plug or
DisplayPort/USB-C reconnects, rotate a physical panel, switch macOS Mission
Control Spaces across dual monitors, or lock/unlock a hardware console session.
The following cases still need independent verification on physical macOS
hardware with existing Screen Recording and Accessibility grants:

- Live dual-display mixed 2× primary + 1× external left (negative origin),
  swapped primary, reversed window travel, and physical boundary spanning with
  real `SCStream` surfaces and #41 overlay panels.
- Live hardware resolution/scale/rotation change, physical cable disconnect
  (single-display fallback), and physical reconnect verifying ColorSync UUID /
  EDID `(vendor, model, serial)` continuity across a new `CGDirectDisplayID`.
- Live Mission Control Space switches (shared and separate Spaces) and manual
  console lock/wake recovery with real `CGDisplayRegisterReconfigurationCallback`
  and `NSWorkspace` notifications.
