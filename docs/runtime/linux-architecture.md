# Linux backend architecture

The [MCP client](mcp-boundary.md) sends requests to a long-lived service.
The service owns snapshots and resolves selectors before handing actions to
the [platform interface](../../crates/sky-cua-platform/src/backend.rs).
Linux-specific routing belongs in the [executor](../../crates/sky-cua-linux/src/actions/mod.rs).

## Subsystems

### Environment probing

`crates/sky-cua-linux/src/env_probe.rs` answers the questions any
desktop-aware code asks: session kind, compositor, portal versions,
AT-SPI availability, virtual input availability. It treats SSH/TTY
sessions with a valid `WAYLAND_DISPLAY` as Wayland even when
`XDG_SESSION_TYPE=tty`.

`crates/sky-cua-linux/src/session_env.rs` and
`crates/sky-cua-client/src/service_launcher.rs` together repair
detached launches that arrive without a full desktop environment. See
[`docs/features/session-env-repair.md`](../features/session-env-repair.md).

### Apps and AT-SPI

`crates/sky-cua-linux/src/apps/discovery.rs` enumerates AT-SPI
application roots. `crates/sky-cua-linux/src/atspi/tree.rs` flattens a
selected app tree into `ElementNode` values, with rich text and value
readback where the controls expose it. See
[`docs/features/atspi-rich-readback.md`](../features/atspi-rich-readback.md).

Selector matching is score-based, not first-match-wins. PID dominates;
class name, instance name, executable name, desktop-file stem, exact
title, and focused-window status all help rank candidates. Title-only
matches no longer steal correlation from focused-window candidates.

### Windowing registry

`crates/sky-cua-linux/src/windowing/registry.rs` aggregates multiple
environment-appropriate backends and merges their results into
`LinuxWindowInfo`. Supported backends: KWin, X11, GNOME Shell
Introspect, the bundled GNOME Shell extension, COSMIC helper,
Hyprland, and i3. Terminal metadata enrichment from `/proc` feeds
`WindowTarget` selectors `tty`, `terminal_pid`, `terminal_command`,
and `terminal_cwd`. See
[`docs/features/kwin-x11-workspace-metadata.md`](../features/kwin-x11-workspace-metadata.md)
for workspace metadata specifics.

### Display topology

`crates/sky-cua-linux/src/displays.rs` discovers monitor topology and enriches
both `EnvironmentInfo.displays` and native window records. Provider order is
desktop-specific: KWin/Plasma through `kscreen-doctor`, GNOME through Mutter
`DisplayConfig`, Hyprland through `hyprctl -j monitors`, COSMIC through
`cosmic-randr list`, and generic X11 through `xrandr --query`.

Display IDs are backend-prefixed connector IDs such as `kwin:HDMI-A-1`,
`gnome:eDP-1`, `hyprland:DP-1`, `cosmic:Virtual-1`, and `x11:Virtual-1`.
Each `WindowInfo` is assigned to the display with the largest intersection,
with `display_intersections` retaining spanning-window truth.

### Capture lanes

The Wayland primary lane is in-process PipeWire frame capture from the
active ScreenCast session, in
`crates/sky-cua-linux/src/portal/screencast.rs` and
`crates/sky-cua-linux/src/portal/pipewire.rs`. The Screenshot portal in
`crates/sky-cua-linux/src/portal/screenshot.rs` is the fallback when
PipeWire fails.

`CaptureInfo` distinguishes:

- `capture.backend` — the selected primary lane.
- `capture.image_backend` — the lane that actually produced the image.
- `capture.capture_scope` — the model-facing scope:
  `primary_display`, `display`, `window`, or `unknown`.
- `capture.logical_rect` — the screenshot rect exposed to the model in
  `DesktopLogical` coordinates.
- `capture.source_logical_rect` — the raw portal or capture-source rect used
  when a backend must translate back into stream-local coordinates. When a
  Screenshot-portal fallback is not covered by the active RemoteDesktop stream,
  this stays unset so snapshot-based portal actions fail closed instead of
  dispatching against the wrong stream.

The split exists because a PipeWire snapshot can downgrade to
Screenshot mid-call, and the agent needs both pieces of truth. The
runtime emits `CaptureBackendDowngraded` diagnostics on downgrade. See
[`docs/research/2026-04-pipewire-vs-screenshot-portal.md`](../research/2026-04-pipewire-vs-screenshot-portal.md)
for the original investigation.

The `capture_desktop` tool captures a single screen, defaulting to the main
(primary) display when no selector is provided. Explicit
`display_id`/`display_name`/`display_index` captures crop to that monitor, and
window-targeted captures activate and focus-verify the window before cropping to
its bounds. There is no whole-virtual-desktop capture scope. If display topology
is unavailable for an omitted selector, the Linux backend returns a single
unscoped desktop capture (`capture_scope=unknown`) and emits a downgrade
diagnostic.

X11 and XWayland have a fallback snapshot path with synthetic root
bounds from `xwininfo` plus child-region recovery. The fallback
elements use conservative structural roles (`x11_container`,
`x11_leaf_region`, `x11_action_region`) rather than fabricating real
widget semantics.

### Input lanes

Backend selection in
`crates/sky-cua-linux/src/env_probe.rs::pick_input_backend()`:

- X11 with XTest available → `XTest`.
- Wayland with RemoteDesktop portal available → `PortalRemoteDesktop`.
- Wayland without RemoteDesktop but with virtual input available →
  `LinuxVirtualInput`.
- Otherwise → `None`.

The runtime does not silently bypass an explicit portal denial. See
[`docs/features/linux-virtual-input.md`](../features/linux-virtual-input.md)
for the COSMIC fallback behavior and adapter calibration.

`PortalRemoteDesktop` uses compositor-scoped coordinates for pointer actions.
On GNOME, current RemoteDesktop sessions require EIS for both pointer and
keyboard input: keyboard text and key chords are resolved against the
compositor-provided XKB keymap before the runtime emits EIS key events.

Physical input action routing lives in
`crates/sky-cua-linux/src/actions/`. `actions/targeting.rs` chooses the
effective pointer or keyboard backend for a request and maps model-facing
coordinates into the selected backend's coordinate plane. The backend-specific
side effects stay behind the crate-local `LinuxActionRuntime` facade so the
routing policy can be tested without creating portal, XTest, or uinput state.

### Coordinate spaces

`crates/sky-cua-linux/src/coords.rs` separates three coordinate
spaces:

- `StreamPixels` — pixels in the screenshot the model sees.
- `StreamLogical` — logical coordinates inside the compositor stream
  or portal session. `PortalRemoteDesktop` consumes this for absolute
  pointer motion.
- `DesktopLogical` — global desktop coordinates in the compositor's
  logical plane. `LinuxVirtualInput` targets this.

For snapshot-based actions, the runtime maps `StreamPixels` to
`DesktopLogical` through `capture.pixel_size` and
`capture.logical_rect`, including monitor offsets. If `logical_rect`
is missing, the runtime fails closed with a structured diagnostic
rather than pretending screenshot pixels are desktop coordinates.
`PortalRemoteDesktop` then subtracts `capture.source_logical_rect` to dispatch
stream-local portal coordinates; if that dispatch source is missing for an
independent Screenshot-portal snapshot, portal actions fail with a structured
request error. `LinuxVirtualInput` and `XTest` dispatch the desktop-logical point
directly. This keeps non-primary and negative-origin display actions aligned
with cropped screenshots.

The shared math helpers live in `crates/sky-cua-linux/src/coords.rs`; the
action-specific decisions about portal stream coordinates, X11 original pixels,
XWayland fallback elements, and Linux virtual desktop-logical targets live in
`crates/sky-cua-linux/src/actions/targeting.rs`.

### Portal session manager

`crates/sky-cua-linux/src/portal/remote_desktop.rs` owns a long-lived
RemoteDesktop and ScreenCast portal session. It selects keyboard and
pointer devices, requests monitor capture, and persists restore
tokens under the per-user state directory. Lifecycle transitions
(`PortalSessionStarted`, `PortalSessionRebuilt`, `PortalSessionRestored`,
`PortalSessionRestoreMiss`, `PortalSessionTokenRotated`) are surfaced
as first-class diagnostics and MCP text summaries.

When the compositor is still waiting on portal approval, the service
emits `PortalApprovalPending` and the MCP text tells the operator to
approve the dialog and retry.

### Overlay and cursor

The overlay-host process (`crates/sky-cua-overlay-host`) is supervised
by the service. It owns visible cursor overlay drawing and system
cursor hiding adapters. See
[`docs/features/agent-cursor-overlay.md`](../features/agent-cursor-overlay.md)
and
[`docs/features/compositor-cursor-hiding.md`](../features/compositor-cursor-hiding.md).

### App-action policy

The [app registry](../../resources/app-instructions/index.json) can override
semantic editing for specific applications. A successful input dispatch
does not establish that text changed. Check a fresh observation.

## Related

- Runtime contract: [`docs/runtime/mcp-boundary.md`](mcp-boundary.md)
- Operations: [`docs/operations/gui-desktop-test-harness.md`](../operations/gui-desktop-test-harness.md)
- Feature index: [`docs/features/`](../features/)
- Research: [`docs/research/`](../research/)
