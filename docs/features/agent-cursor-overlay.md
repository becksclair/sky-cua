# Agent cursor overlay

## Status

Shipped on Linux with WGPU-only production visible rendering on Wayland, and
on macOS with the same renderer on Metal (live-proven 2026-11-13 on macOS
27.2, Apple Silicon, one built-in Retina display; see "macOS panel host" and
Verification). Windows native overlay deferred until a Windows machine is
available for live proof. The layer-shell platform was re-checked live on
KDE on 2026-11-13 after the shared host was split out of it (see
Verification). The last full Linux acceptance is 2026-07-02 on the operator
KDE Wayland desktop (2560x1440 logical) — phone-parity cursor motion: the
structured
`layer-shell-motion-glide` smoke passed (snap at A, unsettled strictly-between
mid-flight via the `motion` echo, exact settle at B), the offline dense-frame
dump shows the momentum bow on redirect and the ripple-free glide until
arrival, and the live stills harness captured the glow + glyph + ripple over
the real desktop (`artifacts/overlay-motion-animations/`). Portal MP4
recording and VM overlay profiles not yet run for this change. The prior
glyph/aura/shadow stills acceptance is 2026-06-27; the prior full VM/commit
acceptance is 2026-06-25 at commit
`00a4eb657237924c0bb3b15ae1ce72ae4e593e2b`.

## Summary

A visible overlay marker showing where the agent is about to click or has
clicked, plus a synthetic cursor composited into the model-facing screenshot
so Codex sees the same placement. The overlay state lives in the service and
is published over a JSON-lines IPC to a separate `sky-cua-overlay-host`
process that owns compositor-specific drawing.

## Contract surface

Public model in `crates/sky-cua-platform/src/model.rs`:

- `AgentCursorState { visible, sequence, model_point, native_point, snapshot_id, window_handle, source_action, updated_at_ms }`.
  `window_handle` names the window the agent acts in: the snapshot's focused
  window, set only when the snapshot was captured from that one window. A host
  that can stack its surfaces with application windows keeps the cursor
  directly above that window; the others ignore it.
- `AgentCursorPoint { x, y, coordinate_space, mapping_id }`
- `AgentCursorCapabilities { backend, renderer_backend, visible_overlay, screenshot_synthetic_cursor, click_through, capture_exclusion, pointer_tracking_backend, pointer_tracking_exact, system_cursor_hide_supported, system_cursor_backend, system_cursor_hidden, needs_user_install, reason }`
- `AgentCursorBackendKind`: production visible rendering currently uses
  `wayland_layer_shell` on Linux, `macos_panel` on macOS, or `none`. `x11_shaped_window`,
  `gnome_shell_extension`, `cosmic_comp_bridge`, and
  `cosmic_transparent_xcursor` remain serialized compatibility values or
  historical capability values, not selectable production renderers for the
  WGPU desktop overlay.
- `AgentCursorRendererBackendKind`: production visible rendering emits `wgpu`
  or `none`. `wayland_shm` remains only for backward-compatible
  deserialization of old status.
- `AgentCursorPointerTrackingBackendKind`: `kwin_effect_signal`,
  `privileged_input_helper`, `x11_query`, `none`.
- `AgentCursorPlane`: `UserVisible`, `ScreenshotSynthetic`
- `AgentCursorSystemCursorBackend`: see `docs/features/compositor-cursor-hiding.md`.
  macOS reports `macos_native` with `system_cursor_hide_supported=false`.
- `capture_exclusion`: the windowing system keeps the overlay out of screen
  captures while it stays on screen. `true` on macOS 27 and later, `false` on
  earlier macOS and on Wayland. The service does not hide a capture-excluded overlay around a capture.
- `AppStateSnapshot.agent_cursor`, `ActionOutcome.agent_cursor` (preserved in compact snapshots)

Service IPC variants: `ServiceRequest::AgentCursorStatus`, `SetAgentCursor`,
`HideAgentCursor`, `ShowAgentCursor`. These are internal and not exposed as
MCP tools.

Overlay-host JSON-lines protocol on `agent-cursor.sock` beside the service
socket (`$XDG_RUNTIME_DIR/sky-cua/` by default) with versioned messages
`hello`, `capabilities`, `set_cursor`, `animate_gesture`, `wait_for_arrival`,
`hide`, `show`, `ping`, `shutdown`. `animate_gesture` carries `AgentOverlayGestureEvent`
for one-shot tap, drag, swipe, and no-no render effects.

`set_cursor` is persistent state. `animate_gesture` is one-shot event intent
with `event_id`, `sequence`, gesture kind, coordinate space, optional mapping
id, bounded points, duration, and source action metadata. The host deduplicates
recent event ids, rejects stale sequences, clamps durations from the generated
spec, and never replays one-shot events after restart.

Every reply from a visible-overlay backend (including `ping`) carries an
optional structured `motion` field — `{ x, y, heading_deg, speed, settled,
pending_gesture_feedback }` — echoing where the glyph
actually is, in the mover's coordinate space. `state` remains the target;
`motion` is the drawn pose. Protocol v3 adds one sequence-aware
`wait_for_arrival` request with `arrived`, `deadline_elapsed`, `superseded`, or
`unavailable` as its structured outcome.

Environment variables (allowlisted in `resources/browser_preflight.py`):

- `SKY_CUA_AGENT_CURSOR` — `auto` (default), `on`, `off`
- `SKY_CUA_OVERLAY_BACKEND` — `auto`, `wayland_layer_shell`, `x11`,
  `gnome_shell_extension`, `none` on Linux; `auto`, `macos_panel`, `none` on
  macOS. `x11` and `gnome_shell_extension` return Noop capabilities with
  explicit unsupported reasons until WGPU hosts exist.
- `SKY_CUA_OVERLAY_HIDE_FOR_CAPTURE` — `auto` (default: hide unless the
  host reports `capture_exclusion`), `always`, `off`
- `SKY_CUA_OVERLAY_HOST_PATH` — explicit path; defaults to bundled binary
- `SKY_CUA_SCREENSHOT_CURSOR` — `auto`, `on`, `off`

Shared visual constants and deterministic fixtures:

- `resources/overlay/agent_overlay_spec.toml` — source of truth for colors,
  timing, geometry, motion, and desktop/Android rendering constants.
- `resources/overlay/agent_overlay_motion_fixtures.json` — cross-language
  motion/effect math samples.
- `resources/overlay/wgsl_animation_fixtures.json` — WGPU shader conformance
  samples for deterministic desktop frames.

### Guided pointing and persistent annotations (guide-only)

For teaching, pointing, and pending-decision feedback without blocking input or
authorizing any action, macOS daemons advertise the independent optional
capability `mac.guidance.v1` (strictly separate from every mutation grant):

- **Public surfaces:** negotiated `mac_guidance` socket RPC, `sky-cua-client
  mac-guidance`, macOS-only MCP tool `desktop_guidance`, and
  `@heliasar/sky-cua` `sky.openGuidance()`.
- **Guide-only recipe (no execution grant):** call `open` to obtain a scoped
  `session_id` and `caller_token`, then `upsert` typed marks (`point`, `halo`,
  `rectangle`, `arrow`, `label`, `ink_stroke`), inspect `status`, and `clear_all`
  or `close`. Guidance requests bypass the desktop input lane, never inject
  input, never steal focus or activation, never hold session presence, and
  enforce cross-session isolation (`caller_token` ownership + service-owned
  mark namespaces).
- **Pending-decision marks:** use `pending_decision` with a `decision_id` and
  optional inert `action_hint` to highlight a target while approval or policy
  is pending (amber/gold dashed frame, `PendingDecisionFeedbackOnly`). Always
  clear with `resolve_decision` (`approved`, `refused`, `stopped`, `superseded`,
  or `target_stale`). Pending-decision marks are visual feedback only — never
  input and never evidence that an action ran.
- **Capture exclusion (#132):** marks stay out of model-visible captures via
  `NSWindowSharingType::None` on verified macOS 27+ or the service's sequenced
  capture barrier on earlier systems; see
  [`docs/features/guided-annotations.md`](guided-annotations.md).

## Behavior

### Idle cleanup policy

The service owns the visual overlay lifecycle. Agents should end their
computer-use session explicitly, and sky-cua hides the overlay as part of that
cleanup path. If an agent turn is interrupted or abandoned, the service idle
watchdog hides the whole agent-cursor overlay after 15 seconds. The same
service cleanup runs lazily before snapshot synthesis, so stale visible cursor
state is not composited into a later capture.

The overlay host does not run an independent idle-hide policy. Its socket loop
uses its timer (a `calloop` timer on Linux, the main run loop's timeout on
macOS) only to advance frame-paced work; it keeps the overlay visible until
the service sends `hide`, `show`, or `shutdown`.

The one lifecycle rule the host enforces itself is that it does not outlive
its owner. A service that is killed cannot send `hide` or `shutdown`, so every
serve loop checks its parent process id on each tick and, when it has changed,
hides the overlay, restores the system cursor, and exits.

On KDE, the KWin shim keeps a separate 8 second fail-safe solely to restore the
system compositor cursor if the service or overlay host dies after hiding it.
The shim does not draw the agent cursor; layer-shell owns all visuals. It emits
`PointerMoved(double x, double y, qulonglong sequence)` while the agent cursor
is visible so the click-through layer-shell overlay can follow the compositor
pointer without shell polling. `PointerStateJson` remains a status/fallback
method. Hide/Show and the failsafe keep the `StateJson` introspection's
`visible` field in sync.


The overlay has two planes that operate independently:

1. **`UserVisible`** — a native overlay surface the user can see on the
   desktop. Production drawing is WGPU-only, through Wayland layer-shell on
   Linux and a click-through panel on macOS.
2. **`ScreenshotSynthetic`** — a marker composited into the screenshot Codex
   receives. Always available when capture is available, regardless of
   visible-overlay support.

Backend selection at `auto`:

- Wayland sessions with `WAYLAND_DISPLAY`: `wayland_layer_shell` attempts WGPU
  on every active output. If WGPU initialization, surface coverage, or frame
  submission fails, the host fails closed with `visible_overlay=false`,
  `renderer_backend=none`, `coverage=none`, structured counts, and a reason.
- KDE/KWin: the layer-shell WGPU renderer owns all visuals. The compiled KWin
  effect, when installed and loaded, is used only as
  `system_cursor_backend=kwin_effect` and
  `pointer_tracking_backend=kwin_effect_signal`.
- Hyprland and other layer-shell compositors: the same WGPU renderer is used.
  When no exact compositor tracker is available, the privileged input helper
  can stream relative evdev motion as
  `pointer_tracking_backend=privileged_input_helper` with
  `pointer_tracking_exact=false`.
- GNOME Shell: the bundled `codex-window-control@openai.com` extension keeps
  its non-overlay window-control DBus APIs. Its cursor actor renderer is
  retired. Explicit `SKY_CUA_OVERLAY_BACKEND=gnome_shell_extension` returns
  Noop capabilities explaining that no WGPU GNOME overlay host is available.
- X11/i3: the shaped-window rectangle renderer is retired. Explicit
  `SKY_CUA_OVERLAY_BACKEND=x11` returns Noop capabilities explaining that X11
  visible overlay requires a follow-on WGPU X11 host.
- `SKY_CUA_LAYER_SHELL_RENDERER=shm` is rejected as a retired legacy renderer;
  production Wayland visuals require WGPU.
- macOS: `macos_panel` creates one panel per screen and renders with WGPU on
  Metal. It needs the main thread and a window-server login session; without
  them (an SSH shell, for example) the host reports Noop capabilities with
  the reason.

Action-driven cursor placement:

- Explicit `x`/`y` action arguments are screenshot pixels and become the
  model-facing cursor point.
- Element-targeted actions use the centre of `resolved_element.bounds` when
  the bounds are in `StreamPixels`.
- Drags update the cursor to the final target point.
- Snapshotless explicit-coordinate actions use native-only cursor state
  rather than stale model pixels.
- Successful pointer actions whose coordinates cannot be mapped clear stale
  cursor state instead of leaking last-cursor pixels.

Capture guard: a capture must not contain the visible overlay. Where the
host reports `capture_exclusion` (macOS 27+), the windowing system already keeps
it out, and the overlay stays on screen through the capture. Elsewhere,
unless `SKY_CUA_OVERLAY_HIDE_FOR_CAPTURE=off`, the overlay controller hides a
visible overlay just before capture and restores it afterward: the service
sends a hide sequence and capture waits for the matching applied barrier
before reading the desktop. On Wayland the host presents transparent frames
on every active surface and counts compositor frame callbacks.
`SKY_CUA_OVERLAY_HIDE_FOR_CAPTURE=always` forces the hide on every host; on
macOS the barrier then orders the panels out and waits until the window
server's window list no longer has them on screen. The synthetic screenshot
cursor is composited regardless.

On macOS, ordinary desktop actions publish the validated destination into
a replaceable slot. The service dispatches input immediately, even during
host startup or a stalled renderer. A worker delivers the latest state with
a call ID in the top-level `set_cursor.sequence`. The host draws the newest
hotspot directly on its next available frame. A successful click adds a
pulse and a completed drag shows its trail at the endpoint. A newer target
replaces obsolete feedback. Refused or cancelled actions withdraw their
preliminary target. Physical drag events and button timing remain independent.
Strict background actions and `SKY_CUA_AGENT_CURSOR=off` bypass visual work.

The action reply describes the requested position. It does not confirm
presentation or the effect in the app. Check `agent_cursor_status` for
`AgentCursorUpdatesDropped` (service) and `OverlayFramesDropped` (host).
With `SKY_CUA_EFFECT_TRACE` set to a private per-daemon path, `dispatch`
marks intent to route input. Follow the same call ID from `cursor_publish`
in the service to `cursor_receive` in the host. On the display containing
the hotspot, `cursor_draw` marks the first drawable frame and `present`
marks its submission. Measure the app callback and independent display
pixels separately.

Each `cursor_publish` has at most one terminal marker. The service records
`lost` if a target is replaced or withdrawn before delivery starts. After
that the host records `lost` only if a pending target is discarded before
submission. A missing reply leaves the result unresolved unless the host
recorded an outcome. Dropping a pulse increments the service update count
without counting a missed target. A key that keeps the previous hotspot
uses call ID zero on the visual socket and starts no new measurement.

Explicit cursor controls and status queries wait for their own replies on
the visual worker. The queue holds at most one explicit request and the
latest action on either side of it. Capture barriers drain prior visual work
before hiding the panels. The service keeps the synthetic screenshot
position even when the host cannot start.

Other desktop backends retain arrival gating for coordinate pointer actions.
When an action is accepted, the service sends both its target and gesture before
dispatch (`prepare_action_visual`). The host's CPU motion driver sails the glyph
toward the gesture start with vehicle-steering physics. The service opens one
asynchronous `wait_for_arrival` exchange; while that connection is held, the
host continues its existing frame-paced `tick()` until the matching gesture
feedback starts or the matching state settles. Physical input is released only
after that structured outcome, so a click or drag cannot overtake the visible
cursor. One absolute eight-second service deadline includes preparation,
connect, host motion, and reply latency; timeout or host failure releases input
with an honest fail-open diagnostic. Unsupported visible overlays add no delay,
and failed dispatch cancels pending visual feedback.

The host lifecycle states are `Hidden`, `VisibleIdle`, `AgentAnimating`,
`CaptureHidden`, `NoNoFeedbackRenderOnly`, and `FailedOrUnsupported`.
`CaptureHidden` takes precedence over animation, shutdown restores compositor
cursor state and releases surfaces, and unsupported or failed WGPU coverage is
reported through structured capabilities instead of prose fallback inference.

### WGPU desktop effects

On Wayland layer-shell with `renderer_backend=wgpu`, visible desktop effects
are rendered by `crates/sky-cua-overlay-host/src/renderer/shaders.rs` in WGSL.
The CPU host validates events, maps coordinates into output-local scene data,
updates bounded uniform/storage buffers, and advances a monotonic clock. It
does not rasterize or precompose edge glow, halo, ripple, trail, cursor
glide/rotation, no-no frames, or cursor pixels for the normal WGPU runtime
path.

The WGPU pass draws a full-screen analytic shader into a premultiplied-alpha
surface. TOML color channels are authored as sRGB 0..255 values and normalized
before upload. The surface policy requires a non-sRGB 8-bit swapchain format
(`Bgra8Unorm`, then `Rgba8Unorm`) and fails closed when neither is advertised;
the shader
returns premultiplied color for `CompositeAlphaMode::PreMultiplied`. Avoiding an
sRGB swapchain here is deliberate: transfer-encoding RGB after premultiplication
can make stored color channels exceed alpha, causing the Wayland compositor to
produce pale or white fringes around translucent edge and cursor smoke.

The analytic effect math is kept in parity with the Android companion's
`OverlayMath`: the shared spec drives identical timing, easing, and amplitude
constants, and the WGSL curves — eased-triangle breathing, the no-no head-shake
envelope, the damped-cosine click bounce, and the eased tap-ripple radius —
match the Kotlin reference. `resources/overlay/wgsl_animation_fixtures.json`
pins the desktop output against the canonical samples, including off-quarter
phases that distinguish the curves, and the GPU conformance test asserts them
on a real adapter.

#### Cursor motion on Wayland (vehicle steering)

The drawn cursor position is owned by a CPU-side motion driver
(`src/cursor_motion.rs` around the pure math in `src/motion.rs`), an op-for-op
port of the Android companion's `OverlayMath.Mover2D` and ambient controller
loop. Every upstream input — `set_cursor` repositioning, gesture events,
compositor pointer telemetry — only moves a *target*; the vehicle model does
the sailing with a bounded turn rate (homing-boosted near the target so it
spirals in instead of orbiting), accel-limited speed with arrive-radius
deceleration, a settle snap that resets the resting nose heading, and a
`CURSOR_MAX_STEP_S` dt clamp. A redirect mid-flight keeps its momentum and
bows the path — the signature curve. Constants come from the shared spec's
`[shared.motion]` unchanged (dp read as logical px, strict phone parity);
tuning for large desktops, if ever needed, is a `[desktop.motion]` follow-up.

The driver steps exactly once per rendered frame at the top of
`OverlaySurfaceHost::draw` (both the tick timer and message replies route
through it), with dt from a monotonic clock and effect timelines on epoch
milliseconds. It also eases the glyph rotation toward the travel heading
(`CURSOR_ROTATE_RATE_DEG_PER_S`, active above
`CURSOR_ROTATE_MIN_SPEED_DP_PER_S`, back to rest when parked; the no-no wiggle
owns rotation while it plays), ramps the smoke-aura alpha in over ~0.8 s on a
cold show, arrival-gates gesture feedback
(`speed == 0 && dist <= GESTURE_ARRIVE_LOGICAL_PX`, feedback clock starts at
arrival), chases the arc-length head of drag/swipe polylines with full
steering physics while the trail traces the ideal path (the phone's signature
pursuit asymmetry), and resamples the trail into `TRAIL_SAMPLES` arc-length
points per frame. Targets are clamped into output bounds before steering so
an off-screen gesture target can never wedge the arrival gate open. The
in-shader drag lerp (`animated_cursor_position`) is retired; the shader draws
at `frame.cursor.xy` with rotation from `surface_size_px.w` and cloud alpha
scaling `halo.w`. Capture hides freeze the driver so restore resumes from the
same pose; plain hides drop the gesture pipeline and re-bloom the aura on the
next show.

Multi-output rendering treats every output as a window into the shared
desktop-logical scene (`surface_host/motion_adapter.rs`): the mover integrates
in global logical space, and the glyph, ripple, and trail are handed to every
output they reach — each translated (unclipped) into that output's local
coordinates while the WGSL clips per-pixel. A glide or a boundary-spanning
gesture therefore renders continuously across a monitor seam, following the
compositor's arrangement (logical positions), instead of clipping at an edge
and popping onto the neighbour. Because each surface applies its own integer
`render_scale`, outputs at different scales stay visually continuous across the
seam; the glyph-visible flag (`flags.x`) tracks cursor presence only, so an
output that receives a gesture scene but not the cursor draws the ripple/trail
without a stray glyph. All logical-px geometry lanes — cursor footprint,
trail stroke, ripple radii/stroke, and the no-no halo radius — scale with the
buffer, so effects keep their authored size on HiDPI / fractionally-scaled
outputs. Cheap per-output culls (footprint reach for the glyph, ripple-radius
reach for the scene) keep the continuous per-frame shader work on the one or
two outputs actually touched.

The ambient edge glow is gated on the agent-in-control lease (`flags.w`), the
desktop analogue of the Android companion's `glowActive`: it lights while the
overlay holds a visible state at full coverage and stays dark otherwise,
deliberately decoupled from per-surface cursor presence.

On the desktop the edge glow is a drifting, domain-warped value-noise (fbm)
field rather than the stroked/blurred band the Android companion draws: a bright
rim hugs the very edge (~0.8mm), a fuller smoke layer banks against the border
and breaks into wisps further in, and the whole effect crawls over time. It is
saturated toward the light-pink palette even in low-density haze, while rim and
body alpha combine as overlapping translucent layers instead of an additive
sum. This keeps the lavender-pink appearance without opaque hot spots. It is
sized in physical units — the host packs each output's logical-pixels-per-
millimetre (derived from the `wl_output` physical size and logical size) into
`surface_size_px.z`, so the rim width and the ~2.5cm containment depth read the
same across monitors of differing DPI. The band is additionally capped to a
fraction of the smaller screen dimension so it stays proportional on small
panels instead of swallowing them. The separate concentric inward waves are
retired on the desktop path — their motion is folded into the glow's drift — so
`inward_waves` is a no-op there while the Android companion still renders
discrete waves from `OverlaySpec.Android`. The desktop edge glow therefore no
longer reads the `glow_*`/`wave_*` stroke/blur spec constants, which remain
authored for the Android renderer.

#### Cursor glyph, smoke aura, and shadow

The agent pointer is a vector glyph (the path is parity with the Android
companion's `agent_cursor.xml`), but it is **not** pre-rasterized into the
texture. `render_vector_cursor` rounds the glyph path (Chaikin corner-cutting,
`CURSOR_CORNER_ROUNDING` iterations) and bakes a **signed distance field** of
that path into the cursor texture's R channel; the shader reconstructs the
black-fill / white-outline glyph from it with `fwidth`-based anti-aliasing at
the final framebuffer resolution. This is the key correctness property: a thin
high-contrast outline pre-rasterized into pixels cannot survive the GPU
minifying the oversized texture (`CURSOR_TEXTURE_SCALE`× the footprint) without
stair-stepping, whereas a smooth SDF samples and mipmaps cleanly and yields a
crisp edge at any per-output scale. The texture therefore carries a full
box-filtered mip chain and is sampled trilinear, and it is a **linear**
(`Rgba8Unorm`) format — an sRGB format would gamma-warp the distance values.

The texture packs four independent fields, not an RGBA image: R = the glyph
SDF (shader arrow), G = the smoke anchor (below), B = a stepped luminance and
A = coverage (both only for the CPU blit fallback / tests). The outline ring
half-width is `CURSOR_STROKE_EDGE` in normalized SDF units; the Rust constant
and the WGSL constant must match (guarded by `stroke_edge_matches_shader_constant`).
The glyph is tinted toward the agent palette — a deep-plum fill rising to a
soft pink-white outline — rather than pure black/white.

The cursor's aura reuses the **edge-glow recipe with the glyph silhouette as
the anchor** instead of the screen border: a centred radial field always reads
as a disc, so `render_vector_cursor` runs a two-pass chamfer distance transform
seeded on the glyph coverage and stores it in the G channel (1 on the outline →
0 at the smoke margin). `cursor_smoke` billows the same domain-warped fbm off
that anchor — fuller near the outline, wisping outward, with the outer boundary
feathered to nothing so the cloud dissolves with no visible edge. The aura's
size is the `AGENT_CURSOR_SMOKE_MARGIN` band, its density is the noise
threshold, and it is sampled at a small up-left uv offset so the cloud centres
on the hotspot rather than the glyph centroid (the arrow body sits down-right
of the tip). It uses the same bounded rim/body alpha union and lifted haze tint
as the edge smoke, so the two effects retain one visual identity.

The grounding shadow is its **own pass rendered under the smoke** (`cursor_shadow`
before `cursor_smoke` in `render_pixel`), sampled from the same SDF at a blurred
mip with a soft falloff. Drawing it under the smoke is deliberate: bundled with
the arrow on top of the smoke it darkens its own pink aura into a smudge;
underneath, it darkens the background and is covered where the smoke is dense.
The smoke's keep-off-the-arrow mask reads the **unshifted** glyph coverage so
shifting the cloud does not punch a gap that exposes the shadow.

Sizing is a startup-budget constraint, not just an aesthetic one:
`CursorImage::load` runs at process start and must finish well under the host's
2-second startup timeout (`HOST_START_TIMEOUT`), or the service kills the
overlay host and only the standalone KWin effect's edge glow survives. The
per-pixel analytic SDF (one polygon/path eval per texel, not per supersample),
the O(n) chamfer transform, and the glyph-bbox-bounded design keep a load that
once ran ~2.1 s down to a few hundred ms.

System cursor hiding (hiding the compositor's real pointer while the agent
overlay is visible) is a separate capability described in
`docs/features/compositor-cursor-hiding.md`. Visible-overlay state and
system-cursor state are independent; failure of one does not disable the
other.

### Shared host and platform adapters

The host is one platform-neutral core with a native adapter per desktop.
`OverlaySurfaceHost` owns the protocol, the cursor target state, the motion
driver, the per-output scene mapping, the renderer, and capability reporting.
A `SurfacePlatform` owns only what is native: one surface per output, the
geometry snapshot, the frame hand-off, the capture barrier mechanism, and the
system-cursor and pointer-telemetry adapters that exist on that desktop.
Wayland layer-shell and the macOS panel are the two implementations. The
service side is the same on both: it spawns the host, talks to it over the
Unix socket, and derives native cursor points from the capture's desktop
rectangle.

### macOS panel host

**Windows.** One borderless, non-activating `NSPanel` per screen, covering
the whole screen including the menu bar: transparent, without a shadow,
non-shareable, `ignoresMouseEvents` (so every click passes through), set to
join every Space and to sit beside full-screen applications, and left out of
window cycling. The process uses the prohibited activation policy: no Dock
icon, no menu bar, and it can never become the active application. (The
accessory policy it used before can: a process launched by another one was
observed taking activation from the user's frontmost application.) Only
public AppKit, CoreGraphics, and CoreFoundation interfaces are used.

**Stacking.** When the cursor state names no window, the panels sit at
screen-saver level, above every application window. When it names one
(`window_handle`, a `CGWindowID`), the panels drop to the normal window level
and are ordered directly above that window, so the user's windows in front
of it also cover the cursor while the agent works in a window behind them.
The target stays where it is in the window order. Raising the target in its
own application puts it in front of the panels; while the overlay is on
screen the host checks every 100 ms that its panels are still directly above
the target and orders them back otherwise. The host checks the same window
list before showing a scoped cursor and whenever its target changes. If the
target is absent (minimized, closed or on another Space) or the list is
unavailable, the panels stay hidden. A visible cursor goes off screen and
its last image is discarded. While the cursor is still requested, the host
checks again on the first tick at least 100 ms after the last check and
automatically orders the panels in when the target returns. At idle this
can take about 200 ms. Changing targets starts a fresh check immediately.
The window server keeps a target's sheets and attached child windows between
it and the panels, so the panels end up above them (observed on macOS 26.6).
Windows still between the target and the panels after a re-order made for
them stay there, and the host stops re-ordering until that set changes.
With several displays, the panel on the display showing the target decides.
If the displays share a Space or the host cannot determine visibility, the
display holding most of the frame decides the order. The window server
does not keep a panel next to a window on another
display, so a host that waited for that would re-order as long as the cursor
was shown. If the target reaches a second display and the list puts that
display's panel below it, the host re-orders once and then accepts it: the
list can read that way after a correct order, and no further order changes it.

When displays have separate Spaces, a window's reported frame can span the
edge even though macOS clips the window to one display. After a title-bar
drag, the visible part can be the smaller one. For a spanning frame the
host asks AppKit which window would receive a click at the center of each
part, looking through up to seven covering windows without sending input.
Only a unique match gets the cursor and gesture feedback. Missing bounds,
a click-through center, or a deeper stack can leave the cursor hidden
until the next unambiguous check.
The host still updates every panel to clear old pixels. A cursor without a
window target and the ambient edge glow keep their desktop-wide behavior.

The `overlay` suite of `just verify-macos-smokes` checks this with a sheet, a
child window, a sibling and an unrelated cover. It also checks stale window
IDs, restoration, full-screen Spaces and a menu opened by an MCP click.
A separate debug host sets `SKY_CUA_OVERLAY_CAPTURE_EXCLUSION=off` for the
pixel check. Its screenshots cannot establish normal capture exclusion.

The `exclusion` suite checks that instead, with the installed service and
overlay from `MACOS_QA_ARCHIVE` in a guest with one 1440 × 900 display.
The fixture starts the installed daemon directly from the authorized guest
session and verifies its PID, executable and package hashes. Launching the
app automatically can select a different permission context. The fixture
disables the synthetic screenshot cursor so it measures the overlay alone.
It neither changes permissions nor tests app auto-launch.

A capture cannot show that an excluded cursor was on screen, so the
presented frames are read from outside the guest, from the framebuffer that
`tart run --vnc-experimental` serves on loopback. Sky Box does not start its
guests that way by itself. `scripts/macos_qa/record_exclusion.py` starts one
that does and runs all of this. By hand, while the suite runs, run on the host:

```
python3 scripts/macos_qa/scanout.py record <file holding the vnc:// URL> scanout.jsonl
```

Stop it after the suite and judge the two together:

```
python3 scripts/macos_qa/scanout.py verify <evidence>/exclusion.json scanout.jsonl
```

The suite alone gives no verdict. `verify` passes only a complete run in which
the presented frames span every capture and the cursor was on the display when
it should have been. It also requires a shareable overlay to be detected in
display captures. Both files hold measurements, not images.

##### Two displays

`macos_qa.panel_recovery` checks the panels on real outputs, one phase at a
time, and can be repeated after a reconnect or a scale change. It starts its
own overlay host on a private socket over synthetic windows. It posts no
input, contacts no daemon and never changes a display. The person at the Mac
does that. Use the overlay host from the archive under test:

```
panel() { PYTHONPATH=scripts uv run --no-project --python 3.12 python -m macos_qa.panel_recovery "$@"; }
panel build --tools "$PRIVATE/tools"
panel displays --tools "$PRIVATE/tools"
panel run --real-desktop --tools "$PRIVATE/tools" --output "$PRIVATE/external-1x" \
  --overlay-host "$UNPACKED/bin/runtimes/darwin-arm64/sky-cua-overlay-host" \
  --overlay-sha256 "$SHA256" --phase external --external-scale 1
```

| Phase | What it covers |
| --- | --- |
| `primary`, `external` | Sibling, cover and menu-level window around a cursor on one display |
| `straddle` | A target over the shared edge, with the cursor on either side and on the edge |
| `move` | The target moves within a display, across the edge and back |
| `fullscreen` | Full screen and off-Space windows on the display named by `--on`, plus the other display when Spaces are separate |
| `reconnect` | One host across a detach and reattach. Prints `ACTION:` when to act, and waits up to `--wait` seconds for each |
| `observe` | Another host's panels across display changes, from `--host-pid` and `--target-window`. The panels must be right within 5 s and hold for 0.9 s. A later misplacement while visible still fails the interval. Shows no window and sends no request |

`report.json` keeps three results apart:

- `order`: the window server's order on each display, sampled every 20 ms, and
  the host's ordering requests. The panel must be directly above the target,
  every display must have one panel, and requests must stop after settling.
  A target across an edge is read on the display holding most of it. The list
  does not establish which pixels macOS shows on the other side.
- `visible_pixels`: measured only with `--pixels`, in the `primary`,
  `external` and `straddle` phases, on a separate shareable host. A whole
  cursor calibrates the covered one at that display's scale. The straddle
  check moves the target across the edge under a stationary cursor. Where a
  sibling becomes exposed, the cursor must disappear. With a shared Space,
  the target and cursor must both remain visible at that spot. The
  capture lists the check's own windows, so no other application can be in it,
  and only counts are written. It needs Screen Recording and never asks for it.
  It shows how those windows compose, not what the display presented.
- `capture_exclusion`: what the host claims and the sharing state the window
  server reports. Only the `exclusion` suite tests captures.

The exit status is 0 for a pass, 1 for a failure, 3 when the samples settle
nothing and 4 when a display, scale or grant is missing. A case that fails
while someone uses the mouse or keyboard settles nothing, so keep hands off.
Unrelated windows are recorded only as `other`.

The watcher counts changes to the global list in `unrelated_reorders`. A
reversed pair that shared a display in either sample also counts toward
`same_display_reorders` and fails the placement or motion check. On detach and
reattach, macOS can move unrelated windows while it rearranges the displays.
Those two cases keep the full counts. They measure `settled_reorders` from the
last sample before the hold through the last sample in it. A missing baseline
or a gap longer than 300 ms across the boundary makes the run inconclusive.
A full-screen fixture can leave a transparent title bar above its own window. The watcher
counts those samples separately in `hidden_titlebar_samples`. A visible bar
or a window from another process still counts in the stack.

After each display change, `reconnect` also checks that the renderer reports
full coverage and as many drawable outputs as the watcher sees displays.
After reattachment it moves the target to the primary display and back
before sending another cursor command. Each time, the panels must be in
order for the hold starting 300 ms after the fixture acknowledges the move.
The continuous `move` test measures the interval from the first misplaced
sample to the first correctly placed one.

Keep the observed target stationary until the observer finishes.
`recovery_window_ms` reports the start of a verified hold using only the
first 5.9 s after the layout change. `recovered_ms` and the verdict cover
the whole interval through the next change or the end of sampling.

In Sky Box, `MACOS_QA_ARCHIVE=<archive> just verify-macos-smokes panel-recovery`
runs the one-display phases, then repeats all of them with a virtual second
display. Without an archive it builds this checkout's overlay host. Call
`sky-box test -- panel-recovery --phase virtual-1x/external` with
`MACOS_QA_SUITE=panel-recovery` to run only matching phases. The virtual
display tests the check and the host's logic, not real hardware.

**Coordinates.** The scene is in `desktop_logical`: global points with a
top-left origin, as `CGDisplayBounds`, Accessibility, and CGEvent report them.
Each screen's geometry snapshot comes from `CGDisplayBounds` (origin and
size), `CGDisplayScreenSize` (density), the backing scale factor (buffer
scale), and the screen's maximum refresh rate (tick cadence). AppKit frames
are used only to place a panel on its screen.

**Rendering.** The shared WGPU renderer runs on Metal, attached to each
panel's content view through the same raw-handle path the Wayland surfaces
use. WGPU's Metal backend names its transparent alpha mode `PostMultiplied`,
but Core Animation composites a non-opaque layer as premultiplied, which is
what the shader emits; the result has no fringes. Presents are unsynchronized
(`Immediate`): the window server composites the panel, so nothing can tear,
and a present never blocks the thread that also serves the socket.

**Capture exclusion (a deliberate decision, 2026-11-13).** The panels are
created with `NSWindow.sharingType = none`, which leaves them out of screen
captures, and the host reports `capture_exclusion=true`. The service
therefore does not hide the overlay around a capture, so the cursor and edge
glow stay steady while the agent observes. The alternative, the Linux
behaviour of ordering the overlay out for every capture, made it blink off
for the length of each observation.

The cost was accepted on purpose: the overlay is also absent from the user's
own screenshots, screen recordings, and screen sharing. Someone recording or
sharing a session sees the agent's effects but not its cursor or glow.
Keeping the overlay in recordings would need the capture filter to exclude
the panels instead (and window captures, which cannot contain other windows,
to skip the hide); that was not chosen.

The exclusion is a property of the operating system. It is proven for display
captures on macOS 27.2, and ScreenCaptureKit is reported to capture non-shareable windows on
some earlier versions, so the host claims `capture_exclusion` only on macOS
27 and later. On earlier versions it reports `false` and the service keeps
hiding the overlay around its captures.

**Threading and pacing.** AppKit is main-thread only, so the whole host runs
on the main thread except frame acquisition. The socket loop waits in the
main run loop: a `CFFileDescriptor` source wakes it when a client connects,
and the wait's timeout is the frame timer. Frames are paced by deadline at
the fastest screen's refresh rate while the overlay is visible, and the loop
idles at 100 ms otherwise. The host acquires one panel's drawable on a
worker thread and presents it before acquiring the next panel's drawable.
It steps the motion driver once after the first successful acquire and
uses that pose for all panels. A visible tick with no drawable leaves
motion unchanged. If an acquire takes more than 50 ms, the host ends the
tick with any earlier presentations intact. It skips drawing until the
acquire ends so the main thread can keep serving requests. If an
acquire is still running when the host is dropped, the panels are ordered
out and kept until the process exits.

**Showing and hiding.** A hidden overlay has its panels ordered out, so it
costs no rendering and no compositing. Showing orders the panels in and skips
frames until the window server lists them on screen, because a drawable
presented to a window that is not being composited is held, and a layer whose
drawables are all held blocks the next frame. AppKit commits ordering on a
later run loop turn. Explicit show commands can wait up to one second for
a drawable. Ordinary action updates return immediately and the frame timer
drives the first draw. A missing target idles until the window returns or
the target changes. A pending point is never reported as settled.

A hide attempts to present a transparent frame, then orders the panels out.
If an on-screen hide presents nothing, the host orders the panels out and
replaces them. The next show begins with blank panels while the host waits
for a drawable. The host replaces the wgpu surfaces once the acquire worker
is idle and retains the old panels until their wgpu surfaces are released.
A capture hide also waits for the window server to remove any retired
panels from the on-screen list.

**Covered panels.** Panels that are on screen stop taking frames when an
opaque window covers every one of them, as the lock screen does. The host
checks for that before each visible frame, on the same AppKit occlusion state
the renderer skips on, and does not advance the motion driver while it holds:
the last drawn pose stays put. After one second without a drawable, the
host abandons feedback and checks for recovery every 100 ms. When a panel
can take a frame again the cursor snaps to the latest target. A pending
display replacement keeps ticking even with a resting cursor and incomplete
coverage. Old panels stay alive until their Metal surfaces are released.

A sleeping display is different: it does not occlude the panels, frames keep
landing, and motion keeps advancing.

**System pointer.** Public macOS interfaces let only the frontmost
application hide the pointer, and the overlay never is frontmost. The system
pointer therefore stays visible, `system_cursor_backend` is `macos_native`
with `system_cursor_hide_supported=false`, and there is no pointer telemetry:
the agent cursor shows where the agent acts and does not follow the user's
pointer.

**Screen changes.** When a display is attached, detached, rearranged, or
changes mode, the host replaces the panels and keeps its renderer. If Metal
is still acquiring a frame, the old panels stay alive off screen until that
acquire finishes. A visible cursor keeps checking for the replacement even
at rest, so the host can bind the new WGPU surfaces and resume drawing on
every display without another cursor command.

## Source paths

- `crates/sky-cua-platform/src/model.rs` — public types and serialization
- `crates/sky-cua-service/src/overlay.rs` — `OverlayController`, state
  ownership, and synthetic screenshot compositing; pure point/state derivation
  lives in `overlay/cursor_geometry.rs` and gesture construction in
  `overlay/gesture.rs`
- `crates/sky-cua-overlay-host/` — overlay host crate
  - `src/surface_host.rs` — the platform-neutral host; submodules
    `surface_host/platform.rs` (the `SurfacePlatform` trait),
    `surface_host/geometry.rs` (the per-output geometry snapshot),
    `surface_host/motion_adapter.rs` (motion-frame → per-surface scene
    mapping), `surface_host/presentation.rs` (whether visible frames are
    reaching a surface), `surface_host/capabilities.rs`,
    `surface_host/renderer_selection.rs`, and `surface_host/teardown.rs`
    (dropping the host while an acquire runs)
  - `src/layer_shell.rs` — the Wayland layer-shell platform (KWin, Hyprland);
    `layer_shell/wayland.rs` (surface creation + SCTK handlers),
    `layer_shell/geometry.rs`, `layer_shell/capture_barrier.rs`
  - `src/macos_panel.rs` — the macOS panel platform;
    `macos_panel/presence.rs` (show/hide state machine),
    `macos_panel/display.rs` (screen geometry and the window-list query),
    `macos_panel/run_loop.rs` (main run loop integration)
  - `src/serve.rs`, `src/serve/` — the serve transports and the per-platform
    socket loops
  - `src/motion.rs` — pure vehicle-steering math (`Mover2D`, angle/path
    helpers), op-for-op port of Android `OverlayMath`
  - `src/cursor_motion.rs` — the stateful `CursorMotionDriver` (target
    precedence, arrival gate, rotation easing, cloud bloom, capture freeze)
  - `src/renderer/` — WGPU renderer, effect scene, uniform/storage buffer ABI,
    WGSL shader source, and offscreen/conformance tests
  - `src/system_cursor.rs` — system cursor adapter trait
  - `src/playground.rs` — interactive desktop pointer playground (preview tool)
  - `assets/cursor-chat.png` — cursor asset, byte-identical to the Chrome
    extension's
- `resources/kwin/effects/sky-cua-agent-cursor/` — C++ KWin cursor shim
- `resources/gnome-shell-extension/codex-window-control@openai.com/` —
  GNOME Shell window-control extension; cursor methods now report retired/
  unsupported instead of drawing a Shell actor
- `scripts/live_agent_cursor_kde_smoke.py`,
  `scripts/live_agent_cursor_x11_overlay_smoke.py`,
  `scripts/live_wayland_layer_shell_overlay_smoke.py` — live smokes

## Verification

Unit and crate-level tests:

```bash
cargo fmt --check
cargo nextest run
uv run python scripts/generate_overlay_spec.py --check
uv run python scripts/generate_motion_fixtures.py --check
uv run ruff format --check scripts
uv run ruff check scripts
uv run ty check scripts
uv run pytest scripts/test_agent_cursor_smokes.py scripts/test_overlay_pointer_animations.py scripts/test_overlay_motion_animations.py scripts/test_generate_motion_fixtures.py scripts/test_overlay_spec_codegen.py
cd android/phone-companion && JAVA_HOME=/usr/lib/jvm/java-21-openjdk ANDROID_SDK_ROOT="$HOME/Android/Sdk" ./gradlew :app:testDebugUnitTest --offline
python3 scripts/build_plugin.py
```

Cursor-motion parity and evidence:

- Cross-language mover fixtures: `resources/overlay/agent_overlay_motion_fixtures.json`
  gains `mover_trajectory`, `approach_angle`, `wrap_radians`, and
  `trail_resample` families generated by `scripts/generate_motion_fixtures.py`
  (Kotlin `OverlayMath.Mover2D` is the behavioral reference; the generator is
  fixed, never Kotlin). Consumed by Kotlin `OverlaySpecFixtureTest` and the
  Rust `motion::tests` fixture consumer. Heading comparisons are wrapped
  (`|wrap_radians(expected − actual)| ≤ tol`), mid-flight samples use
  `tolerance.mover`, settled samples the default.
- Deterministic offline motion frames (GPU adapter required):
  `SKY_CUA_CAPTURE_MOTION=1 cargo nextest run --release -p sky-cua-overlay-host -E 'test(capture_motion_frames_when_requested)'`
  steps the real motion driver + renderer at fixed dt through corner-glide,
  mid-flight redirect, swipe-chase, and arrival-gated-tap scenarios (raw
  frames + manifest under `/tmp/overlay-demo/motion`, for manual channel/
  frame inspection). `scripts/overlay_motion_animations.py --offline` is the
  self-contained contact-sheet path: it re-runs the same deterministic
  capture into its own temp dir and montages those frames — it does not
  consume a pre-existing manual dump.
- Live motion harness (operator KDE Wayland, human-judged):
  `uv run python scripts/overlay_motion_animations.py` — drives the overlay
  host directly on a private socket (no service, no real input), records via
  the ScreenCast portal (spectacle-stills fallback), and writes contact
  sheets to `artifacts/overlay-motion-animations/`.
- Structured pass/fail glide smoke:
  `python3 scripts/live_agent_cursor_kde_smoke.py --mode layer-shell-motion-glide`
  asserts snap-on-first-show, an unsettled mid-flight pose strictly between
  the endpoints via the `motion` reply echo, and exact settle at the target.

The overlay-host crate includes WGPU shader validation, compute conformance
against `resources/overlay/wgsl_animation_fixtures.json`, and offscreen render
invariants for hidden transparency and deterministic visible frames. The cursor
glyph path has its own unit coverage: the texture is the footprint-plus-smoke-
margin size, the smoke anchor saturates inside the glyph and falls to zero in
the far margin, the corners are transparent, and `stroke_edge_matches_shader_constant`
guards the Rust↔WGSL stroke-width constant against drift. On-screen cursor
quality still needs visual inspection of a recording.

VM acceptance via `scripts/run_gui_testing_vm_smoke.py`:

```bash
uv run python scripts/run_gui_testing_vm_smoke.py --host 127.0.0.1 --port 22222 --user skycua --ssh-option StrictHostKeyChecking=no --ssh-option UserKnownHostsFile=artifacts/testing-vm/known_hosts --profile kde-kwin-effect-system-install --vm-name testing-vm --libvirt-uri qemu:///session --desktop-env KDE --wayland-display wayland-0
uv run python scripts/run_gui_testing_vm_smoke.py --host 127.0.0.1 --port 22222 --user skycua --ssh-option StrictHostKeyChecking=no --ssh-option UserKnownHostsFile=artifacts/testing-vm/known_hosts --profile wayland-layer-shell-overlay --desktop-env Hyprland --wayland-display wayland-1
uv run python scripts/run_gui_testing_vm_smoke.py --host 127.0.0.1 --port 22222 --user skycua --ssh-option StrictHostKeyChecking=no --ssh-option UserKnownHostsFile=artifacts/testing-vm/known_hosts --profile i3 --desktop-env i3
```

Latest accepted artifacts:

- Package staging proof:
  `/home/bex/projects/sky-cua/dist/plugin/sky-cua`
- Latest VM all-profile overlay/desktop lanes:
  `/workspace/artifacts/gui-desktop-smoke/wayland-pointer/20260625T083156Z`,
  `/workspace/artifacts/gui-desktop-smoke/targeted-screenshot/20260625T083319Z`,
  `/workspace/artifacts/gui-desktop-smoke/display-screenshot/20260625T083321Z`,
  `/workspace/artifacts/session-env-smoke/20260625T083324Z`,
  `/workspace/artifacts/text-readback-smoke/20260625T083327Z`,
  `/workspace/artifacts/gui-desktop-smoke/codex-desktop/20260625T083328Z`,
  `/workspace/artifacts/opencode-zenity-smoke/20260625T083332Z`,
  `/workspace/artifacts/opencode-kdialog-smoke/20260625T083402Z`,
  `/workspace/artifacts/pi-zenity-smoke/20260625T083546Z`,
  `/workspace/artifacts/pi-kdialog-smoke/20260625T083750Z`,
  `/workspace/artifacts/codex-e2e/agent-cursor-kde/0625083829345047-kwin-nested`, and
  `/workspace/artifacts/codex-e2e/agent-cursor-kde/0625083835737905-kwin-user`.
- Final operator desktop acceptance:
  `artifacts/final-desktop-overlay-acceptance/0625082705147305-vis`,
  `artifacts/final-desktop-overlay-acceptance/0625083856230087-hide`, and
  `artifacts/final-desktop-overlay-acceptance/0625083911586546-click`.
- KDE/KWin WGPU layer-shell Package E proof:
  `/workspace/artifacts/codex-e2e/agent-cursor-kde/0625053947174748-vis`
- Screenshot-synthetic preservation:
  `/workspace/artifacts/gui-desktop-smoke/targeted-screenshot/20260625T053958Z`
- KDE/KWin layer-shell visuals plus compiled cursor shim:
  `artifacts/kde-framebuffer-cursor-proof/kwin-system-install/20260515T132649888064Z/host-summary.json`
- KDE/KWin layer-shell sequence: `/workspace/artifacts/codex-e2e/agent-cursor-kde/0515100302670580-syn`, `/workspace/artifacts/codex-e2e/agent-cursor-kde/0515100303845615-vis`, `/workspace/artifacts/codex-e2e/agent-cursor-kde/0515100305142807-hide`, `/workspace/artifacts/codex-e2e/agent-cursor-kde/0515100306568235-click`
- Hyprland layer-shell: `/workspace/artifacts/codex-e2e/agent-cursor-wayland-layer-shell/20260515T142710878162Z/`
- X11/i3 unsupported contract:
  `/workspace/artifacts/codex-e2e/agent-cursor-x11-overlay/20260625T054024051391Z`
- GNOME Shell actor renderer: retired; window-control API remains packaged
- COSMIC patched bridge: `artifacts/cosmic-framebuffer-cursor-proof/20260515T142538562074Z/host-summary.json`
- COSMIC transparent Xcursor: `artifacts/cosmic-transparent-xcursor-cursor-proof/20260516T073232164704Z/host-summary.json`

macOS verification:

- `just verify-rust` on macOS compiles and tests the shared host, the
  renderer (including the GPU conformance and offscreen tests, on Metal), and
  the macOS platform's pure parts (`macos_panel::presence`,
  `macos_panel::display`). The Linux side of a shared change is checked with
  `cargo check --workspace --all-targets`, clippy, and
  `cargo nextest run -p sky-cua-overlay-host` in an arm64 Linux container;
  that proves compilation and unit behaviour, not a live Wayland session.
- Live KDE check of the layer-shell platform after the shared host was split
  out of it, 2026-11-13, operator KDE Wayland desktop (2560 x 1600 at scale
  1.5, Intel graphics on Vulkan), debug build of the branch head:
  `cargo nextest run -p sky-cua-overlay-host` passes; the structured smokes
  `live_agent_cursor_kde_smoke.py --mode layer-shell-motion-glide`,
  `--mode layer-shell-hide-for-capture`, and
  `--mode layer-shell-debug-visible` pass; and a direct protocol run shows
  `lifecycle_state=backend_ready` from startup, a glide that is unsettled
  mid-flight and settles exactly on its target, the capture barrier applying
  its sequence over ten hide/show cycles (the screenshot taken during the
  barrier has no edge glow, the one before it does), a tap gesture reaching
  its arrival, a clean shutdown, and the host exiting 0.08 s after its parent
  is killed. Not run: the click-through smokes (they inject real input), the
  KWin effect lanes, and Hyprland.
- There is no automated live test. Run the host directly with
  `sky-cua-overlay-host serve --socket <relative path>` and send protocol
  messages (one JSON line per connection), or drive it through an isolated
  daemon as described in
  [`macos-desktop-backend.md`](macos-desktop-backend.md). Use the debug
  profile: a build into `target/release` replaces the binary a registered
  release daemon spawns.
- Live proof, 2026-11-13, macOS 27.2, Apple Silicon, one built-in Retina
  display (1728 x 1117 points at 2x, 120 Hz), debug build unless noted:
  - Host alone: capabilities report `macos_panel`, `wgpu` on Metal, full
    coverage, `click_through`, and `macos_native` with hide unsupported. A
    cursor target shows the glyph, smoke aura, and edge glow with no fringes;
    a second target glides (a mid-flight sample is unsettled at 950 px/s) and
    settles exactly on the target.
  - Capture barrier (used only when the hide is forced): a sequence-bearing
    hide replies with the applied
    sequence in a median of about 10 ms and the window list shows no panel
    on screen; 240 hide/show cycles at 0, 30, and 200 ms spacing had no
    failure and no reply slower than 25 ms.
  - Through an isolated daemon and a scratch TextEdit document: the first
    pointer action spawns the host; the agent cursor's native point and the
    host's settled pose equal the action point; physical input is held until
    the glide arrives; the click and the typing that follows land in the
    document through the visible overlay.
  - Capture exclusion: with the overlay visible, a whole-display capture
    and five window observations ran while the window list was sampled
    continuously; the overlay was on screen in every sample, the host kept
    presenting frames, and the display capture contains no edge glow. Before
    the panels were made non-shareable, the same capture with the hide
    disabled contained the glow and the glyph, and with the hide enabled it
    contained neither.
  - Lifecycle: the service's idle cleanup hides the overlay about 16 s
    after the last request and leaves the host running; the host exits with
    a terminated daemon, and within 0.1 s of a killed one.
  - Screen change: forced in a development build about once a second for
    seven seconds; each replacement kept full coverage, the frame rate, the
    capture barrier, and the glide.
  - Release build: about 0.3% of one core hidden, about 12% visible with
    the edge glow animating at the display's 120 frames per second, 0.3 ms
    median reply latency, and about 90 ms from process start to the first
    reply.
  - The stdin/stdout transport shows the overlay and applies the capture
    barrier as the socket transport does.
- Live proof of covered panels and display sleep, 2026-11-14, same Mac,
  host alone, debug build. The cover is an opaque window above the
  screen-saver level:
  - Motion holds: with the cursor parked at (400, 400) and the display
    covered, a new target at (1200, 700) replied unsettled and eight samples
    over 2 s all reported (400, 400). After the cover was removed the pose
    moved within 160 ms, glided, and settled on the target 1.7 s later. The
    build before this change reported the pose advancing to the target while
    covered and already parked there when uncovered.
  - Request wait: a request sent 2 s into a cover replied in 1 ms; requests
    sent 0.3 s and 0.6 s into one waited 0.9 s and 0.6 s.
  - Gesture sent while covered: a tap at (1200, 700) replied in 1.3 ms and
    its arrival wait ended `unavailable` in 0.9 ms. A later target at
    (900, 500) followed. After uncovering, the cursor glided to (900, 500),
    never moved toward the tap point, and reported no pending feedback.
  - Gesture gliding when the cover landed, with no request during the
    cover: abandoned by the frame timer alone; after uncovering the cursor
    returned to its state target with no feedback.
  - Hide and show under one cover, then a tap, uncovered 0.5 s later: the
    arrival wait ended `unavailable` in 0.2 ms and the tap never played;
    the cursor settled on the later target.
  - Tap abandoned under cover, arrival wait sent 0.4 s after uncovering:
    `unavailable`, not an arrival.
  - Cost while covered: 159 wakeups/s and 1.2% of a core in the first
    second, then 11 wakeups/s and 0.2%; 136 wakeups/s and about 15% while
    shown.
  - Coming under cover: sampled every 2 ms across five covers, AppKit's
    occlusion state flipped between covered and shown for about 350 ms
    before settling. In two of the five, a frame started in a shown interval
    blocked the host for 1 s; the build before this change did the same.
    The flicker was inferred from the host's motion echo while screen
    capture was running; read directly on 2026-12-01 it did not reproduce,
    and the block has a different cause (see that record).
  - Display sleep (`pmset displaysleepnow`, display confirmed asleep): a
    new target replied in 0.4 ms, and the pose advanced and settled while
    the display slept, so the panels were still taking frames.
- Live proof of window stacking, 2026-11-15, same Mac, release build,
  isolated daemon driven through the MCP client. Another application stayed
  frontmost throughout and never lost activation; the overlay host never
  became frontmost.
  - After a click in a background TextEdit window, the window list read:
    the frontmost application's window, the overlay panel at the normal
    level, then the TextEdit window.
  - Raising the TextEdit window through Accessibility put it in front of the
    panel; 450 ms later the panel was directly above it again.
- Window stacking in a macOS 26.6.2 guest, 2026-12-15, one 1440 × 900
  display, debug builds. An independent window list and an AppKit order
  trace covered 25 phases. No ordering calls continued after settling.
  - Before the fix, showing a cursor for a minimized or closed window
    put the panel ahead of unrelated windows. Switching a visible cursor
    to a window on another Space put it over the full-screen application.
    The fixed host kept those panels off screen. Restoring the window
    or returning to its Space brought the panel back without another show.
    A target in the foreground full-screen Space had its panel above it.
  - A background MCP button click changed the target title and opened a
    layer-101 menu over the action point, above the normal-level panel.
    The cover application kept focus, although the target window moved
    ahead of the cover. The physical pointer stayed at its original point.
    AppKit's menu tracking causes that raise, as the
    [menu measurements](../research/2026-12-macos-desktop-probes.md#covered-appkit-controls-and-menus)
    show. The `menu` smoke now covers this case.
  - With capture exclusion explicitly off, an opaque cover clipped the
    cursor at its edge. Moving the cover aside exposed the whole glyph.
    The default host on this guest reported no capture exclusion and
    confirmed a sequence-bearing hide.
- Two displays in a macOS 26.6.2 guest, 2026-12-15, `panel-recovery` suite,
  release host, a 1440 × 900 display and a virtual second one at scale 1 and 2.
  No real second display was attached.
  - Before the fix, the host kept re-ordering every 100 ms over a target on
    one display, and over some targets across the shared edge. Other ordering
    requests did not change the listed order either.
  - The fixed host stopped ordering in every case, through movement, full
    screen, a detach and a reattach. One target across the edge settled with
    the smaller side's panel listed below it.
  - The initial display probe read the Spaces setting before AppKit started.
    It missed the separate Spaces setting and skipped two full-screen checks
    on each output. The probe now compares its answer with the running fixture.
  - The cursor appeared on the smaller side of the window in 30 earlier
    trials. A contrasting sibling later showed that macOS had clipped the
    target there. Before the fix the cursor changed 583 square points over
    that sibling. After the fix the same comparison found zero at both
    scales. These measurements used separate Spaces.
  - A separate guest check dragged the title bar in each direction and
    released it on the smaller side. The window was visible on that side
    both times. The cursor changed pixels only over the visible target.
- Two physical displays on macOS 27.2.1, 2026-12-15, release 0.12.13 with
  separate Spaces. The primary was 2× and the display on its left was 1×.
  - Before unplugging and after reconnecting, the cursor followed the target
    on each display and across the boundary. The cover clipped the glyph.
    The shareable control left no glyph over the exposed sibling.
  - After reconnecting, 44 placement, movement and Space checks passed.
    On the primary, the original watcher counted an invisible title bar.
    On the external, entering full screen reversed 12 pairs in the global
    window list and then reversed them back. No pair shared a display.
    No ordering request continued after settlement.
  - During the physical cable check the panels recovered in 700 ms and
    876 ms. The full passive trace failed both intervals. A sample just
    before the display list updated on return and a later deliberate target
    move both showed misplaced panels. After that move, the target stayed
    above its panel for 1.08 s. The first 5.9 s after each change showed
    at least 5 s of stable placement after recovery.
  - In a separate macOS 26.6.2 guest, a test build delayed one Metal frame
    acquisition across reattachment. With the old renderer and a resting
    cursor, only one of two displays had a drawable surface until the next
    cursor command. The new renderer resumed drawing on both displays
    without a command, at 1× and 2× external scale. This reproduces a cause
    of delayed ordering. The physical trace lacks frame acquisition timing,
    so it cannot establish that the same thing happened there.
- Cursor pixels in captures, 2026-12-15, `exclusion` suite, disposable guests
  with one 1440 × 900 display, at scale 2 on macOS 27 and scale 1 on 26. The service and overlay were
  installed from the v0.12.11 archive. Captures used ScreenCaptureKit, and the
  service's own screenshot cursor was off.
  - macOS 27.2 (26B123), `capture_exclusion=true`: one run of the final suite
    took 46 captures against 1,844 reads of the display. The cursor was on the
    display in every frame around its 10 cursor-on captures, and the glow kept
    changing. All five display captures and five AppShots matched the
    cursor-off captures, with no glyph or glow pixels.
  - macOS 26.6.2 (25G83), `capture_exclusion=false`: the cursor left the
    display for each of 10 captures and came back. None contained it. That run
    also took 46 captures, against 1,973 reads of the display.
  - On both versions the same overlay binary with shareable panels was found
    in five of five display captures, and the captures after it was hidden
    were clean.
  - A window AppShot holds only its target window, so a shareable overlay was
    absent from it as well. Clean AppShots therefore do not prove exclusion;
    the display captures do.
- Live proof of frame acquisition off the main thread, 2026-12-01, macOS
  27.2.1, one built-in display, screen capture paused, host alone. Each
  cover was an opaque window above the screen-saver level, checked by a
  separate window whose occlusion state AppKit reported as covered.
  - Cause: a `sample` during a stall showed the main thread in
    `CAMetalLayer nextDrawable`, waiting on a semaphore. Stalls began 110 to
    160 ms after the cover process was launched. Read every 10 ms across
    five covers, the occlusion state changed once each way, with no flicker.
  - Pinging every 2 ms across eight covers, debug builds: the previous
    build blocked for about 1 s in 8 of 8 (5 of 8 in an earlier run without
    the checking window). With the acquire on a worker, the slowest reply
    took about 50 ms, and frames resumed after uncovering at the same time as
    before.
  - Requests sent 0.25 s into a cover, debug builds, previous build then
    worker build: a plain hide 562 then 1 ms, a sequence-bearing hide 516
    then 11 ms, a gesture 1872 then 922 ms, a new cursor target 1002 then
    930 ms. The pose held during the stall in both; the gesture's arrival
    wait ended `unavailable` at once in both. A shutdown replied in 1 ms
    and the process exited 7 ms later.
  - Optimized builds without covers: first show 106 to 118 ms (previous
    117 to 153 ms); 60 hide and show pairs per run, two runs, no failure;
    about 118 frames per second against the display's 120; about 1 ms of
    CPU per frame, within this machine's noise of the previous build;
    hidden cost unchanged. A frame takes about 7 ms median including its
    acquire on both builds, most of it waiting for a free drawable.
  - Over 10 s visible, a debug build presented a frame on all 1,249 ticks;
    no acquire hit the 50 ms wait (slowest 19 ms).
  - Fresh starts without covers, debug builds: 30 per build, first show
    301 ms median and 343 ms slowest (previous 320 and 361), every one
    drawing. In one earlier run of the worker build, out of about 45 starts
    in all, the first show took 1.3 s and the motion echo stayed empty for
    about 25 s, which suggests nothing was drawn. It did not recur and its
    cause is unknown.
  - KDE layer-shell smokes on an Ubuntu 26.04 ARM64 Parallels guest
    (Plasma 6.6.6, Wayland, llvmpipe) at the first version of this change:
    `layer-shell-motion-glide`, `layer-shell-hide-for-capture` and
    `layer-shell-debug-visible` passed.
  - Tried and dropped on the way: a 200 ms stable-visibility hold after an
    observed occlusion (6 of 8 covers still blocked, and every uncover
    resumed 250 ms later) and a third drawable (6 of 8 blocked).
- Live proof for [issue #48](https://github.com/becksclair/sky-cua/issues/48),
  2026-12-01, macOS 27.2.1, debug builds. An opaque window covered both
  displays. On the external 180 Hz display, full-display capture sampled
  stale cursor and glow on main after an occluded hide and after a hide
  during an in-flight acquire. The fix showed no stale samples across five
  skipped hides covering both paths. Six uncovered hides kept their panels
  and showed no stale samples. In four sentinel-confirmed covers, the
  slowest ping was 54 ms.
  - On a 180 Hz external display and a 120 Hz built-in display, the first
    worker build acquired both drawables before presenting either. The
    built-in display's drawable wait delayed the external display. Across
    three trials per debug build, the external panel's median Metal
    presentation rate dropped from 132.1 to 118.7 fps. The host now presents
    each panel before acquiring the next drawable.

## Pointer playground

`sky-cua-overlay-host playground` is an interactive desktop preview of the agent
cursor — the desktop analogue of the Android `PointerPlaygroundActivity`. It opens
a maximized, input-capturing Wayland layer-shell surface, hides the system cursor,
and draws the real agent cursor glyph wherever the pointer moves, so the
computer-use pointer can be eyeballed over live content or a controlled backdrop.

```bash
# transparent: the agent cursor over your live desktop content
./target/release/sky-cua-overlay-host playground

# controlled backdrops for contrast checks (grid mirrors the Android playground)
./target/release/sky-cua-overlay-host playground --backdrop grid
./target/release/sky-cua-overlay-host playground --backdrop dark
./target/release/sky-cua-overlay-host playground --backdrop light
```

- Wayland-only, via the layer-shell renderer (`src/playground.rs`), which drives
  the production `WgpuOverlayRenderer` with the production `CursorImage`, so the
  previewed glyph is rendered by the same SDF / smoke / shadow shader path as the
  real desktop cursor. It is a distinct production path from the KWin compositor
  effect, so on KDE it previews the layer-shell rendering rather than the
  effect's.
- It owns pointer input while open (you cannot click the apps behind it). Move
  the mouse to preview; quit with Ctrl-C — the compositor restores the real
  cursor on exit.
- For a non-disruptive bounded check, wrap it: `timeout -k 2 4
  ./target/release/sky-cua-overlay-host playground --backdrop grid` and capture
  with `spectacle -b -n -f -o <path>` (grim needs wlr-screencopy, which KWin does
  not expose).

## Known limitations

- On KWin with fractional scaling and panels, KWin renders the visible
  hardware cursor offset by roughly the work-area origin during
  RemoteDesktop-driven input, on both the EIS and legacy portal lanes.
  Input dispatch is unaffected: clicks land at the requested coordinates,
  matching the agent cursor, and the offset ghost cursor is KWin's visual
  artifact. Verified live on Plasma (scale 1.5, left panel) on 2026-06-10
  with synthetic-cursor captures and a small-button click probe.
  Installing the sky-cua KWin cursor shim hides the system cursor while
  the layer-shell agent cursor is shown, which removes the visual confusion;
  install or update it with `python3 scripts/install_kwin_effect.py` (see
  [`compositor-cursor-hiding.md`](compositor-cursor-hiding.md)).
  `SKY_CUA_PORTAL_EIS=never` forces the legacy pointer lane for input-lane
  debugging.

- **Windows overlay is deferred.** The shared model and IPC contract were
  designed not to make Windows harder, but no Windows live proof exists yet.
  The Windows backend reports `visible_overlay=false` with a clear reason.
- **macOS: the system pointer stays visible.** Hiding it needs either the
  frontmost application or a private interface. When physical input moves the
  real pointer to the action point, the agent cursor and the pointer overlap.
- **macOS 27+: the overlay is not in screenshots, recordings, or screen
  sharing.** This follows from the capture-exclusion decision above. On
  earlier versions the service hides the overlay only for its own captures;
  what other applications capture there is untested. It also
  means a screenshot cannot be used to judge the overlay visually on macOS;
  the window list, the host's structured replies, and looking at the screen
  are the evidence. For visual debugging, start the daemon with the
  development switch `SKY_CUA_OVERLAY_CAPTURE_EXCLUSION=off`: the panels are
  then shareable, the host reports `capture_exclusion=false`, and the service
  falls back to hiding the overlay around its own captures. It is not an
  operator setting and the installer does not forward it.
- **macOS: capture exclusion is proven on macOS 27.2 only.** The host claims
  it from macOS 27 on; 27.0, 27.1 and releases after 27.2 are untested. Before
  macOS 27 the overlay blinks off for each capture, as on Linux. That path is
  exercised on macOS 26.6.2 only. Multiple displays are untested on both.
  `SKY_CUA_OVERLAY_HIDE_FOR_CAPTURE=always` forces the hide on any version.
- **macOS: remaining gaps.** Cursor visibility with shared Spaces across
  physical displays, on the lock screen and without a window server remains
  unverified. An opaque window above the screen-saver level tested covering.
- **macOS: frames stop for about a second when visible panels become
  covered.** The window server can stop compositing the panels before AppKit
  reports the occlusion, and a frame acquired in that gap waits in
  `CAMetalLayer nextDrawable` until the window server releases a drawable,
  about a second later. AppKit still reports the panels visible when the
  frame starts, so checking occlusion first cannot prevent it (issue #36).
  The acquire runs on a worker thread, so the host keeps answering, but a
  request that waits for a frame to land (a show or new cursor target, a
  gesture) still waits up to its 1 s present wait.
- **macOS: frames are timer-paced, not display-linked.** Presents are
  unsynchronized and paced by a deadline timer at the refresh rate, as on
  Linux, so an occasional frame can land one refresh late.
- **macOS: no playground.** `sky-cua-overlay-host playground` is
  Wayland-only.
- **X11 and GNOME visible overlays are unsupported until WGPU hosts exist.**
  Their old production-visible renderers were retired so callers do not see a
  second visual implementation with weaker effects and capability reporting.
- **Wayland SHM visible rendering is retired.** The `wayland_shm` renderer
  enum value remains for old JSON only; `SKY_CUA_LAYER_SHELL_RENDERER=shm`
  reports unsupported instead of drawing CPU pixels.
- **KWin cursor shim needs system install for production.** User-level
  install under `~/.local/lib/qt6/plugins/kwin/effects/plugins` does not get
  discovered by a running KWin process even with explicit `loadEffect` and
  reconfigure. The accepted production lane installs under `/usr` via
  `kde-kwin-effect-system-install`. See
  `docs/research/2026-05-kwin-effect-discovery.md` for the investigation.
- **Generic Wayland layer-shell cannot hide the system cursor.** Click-
  through layer-shell surfaces have an empty input region and do not own
  pointer focus, so they report `system_cursor_hide_supported=false`.
- **Unpatched COSMIC has no global cursor-hide path.** The
  `cosmic_transparent_xcursor` mode is a VM-only fallback that requires the
  COSMIC session to start with `XCURSOR_THEME=sky-cua-blank`. It does not
  restore a normal cursor when the overlay hides. See
  `docs/research/2026-05-cosmic-cursor-hiding-options.md`.
- **No-no input interception and sound are follow-on work.** The WGPU renderer
  can draw the no-no render effect, but click interception and audio feedback
  are not part of this shipped contract.
- **Wayland motion constants follow the phone.** Glide speed is 950 logical
  px/s, so a corner-to-corner traverse on a large desktop takes seconds and
  the arrival-gated ripple fires visibly after the (already-dispatched)
  click. If that reads badly in practice, the tuning valve is a
  `[desktop.motion]` spec override, not divergent hardcoded constants.
- **Wayland pointer telemetry glides.** Physical/compositor pointer movement
  retargets the mover instead of teleporting the glyph, so the agent glyph
  trails a fast human-driven flick with momentum curvature. Deliberate
  (everything sails); judge with the harness's `fast_flick` scenario.
- **No aura fade-out on hide.** The desktop stops rendering entirely when
  hidden, so only the bloom-in half of the phone's cloud fade exists.
- **L-shaped multi-monitor dead zones.** A glide passing through a point
  inside the union bounding box but outside every output has no surface to
  draw on for those frames — physically correct (there is no screen there),
  and it follows the arrangement: the glyph reappears where the next output
  begins rather than popping at an edge.
- **Live motion recording is KDE/portal-dependent.** The harness's primary
  recorder needs `org.freedesktop.portal.ScreenCast` + PipeWire + GStreamer
  and shows one share dialog on first run (restore token persisted under the
  gitignored artifacts dir); the fallback is a ~2 fps spectacle still loop.
  Recordings capture the operator's live desktop — never commit them.

## Related

- Research: [`docs/research/2026-05-kwin-effect-discovery.md`](../research/2026-05-kwin-effect-discovery.md)
- Research: [`docs/research/2026-05-x11-shaped-window-vs-layer-shell.md`](../research/2026-05-x11-shaped-window-vs-layer-shell.md)
- Companion feature: [`docs/features/compositor-cursor-hiding.md`](compositor-cursor-hiding.md)
- macOS desktop backend: [`docs/features/macos-desktop-backend.md`](macos-desktop-backend.md)
- Guided pointing and persistent annotations: [`docs/features/guided-annotations.md`](guided-annotations.md)
- ROADMAP entries: [`ROADMAP.md`](../../ROADMAP.md) under "Linux desktop
  parity" and "Phase: macOS parity"
