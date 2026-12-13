# macOS application launch

## Status

Implemented behind an explicit machine-level opt-in. Off by default.
The Linux isolated-desktop contract in
[`isolated-xpra-desktop.md`](isolated-xpra-desktop.md) is unchanged.

## Summary

On macOS, `desktop_launch_app` opens one installed application, identified by
its bundle identifier, in the user's shared desktop session. It returns the
application's own process id and, only when exactly one window results, a
destination AppShot of that window. It never runs a command line.

## Opt-in

A normal Mac session is shared with the user, so the tool is withdrawn until
the machine config enables it:

```toml
# ~/.config/sky-cua/sky-cua.toml
macos_app_launch = true
```

- `SKY_CUA_MACOS_APP_LAUNCH=0` (also `off`, `false`, `no`) vetoes the feature
  for one process. The variable can only disable; it never enables, and an
  unrecognised value fails closed.
- The MCP client reads the policy when a session starts. Without the opt-in,
  `tools/list` omits `desktop_launch_app` and a direct call returns
  `MacosAppLaunchDisabled` without contacting the service. Enabling it needs
  a new session.
- The service rereads the config on every `LaunchInstalledApplication`
  request and refuses with `MacosAppLaunchDisabled` when it is off. Setting
  `macos_app_launch = false` therefore stops launches immediately, including
  from sessions that started while it was on and from a service that was
  already running. An unreadable config refuses.

## Selector

- `bundle_id` is the only argument, for example `com.apple.TextEdit`. It must
  be reverse-DNS: at least two dot-separated segments of ASCII letters,
  digits, `-` and `_`, at most 255 bytes.
- `command`, `args`, paths, URLs, whitespace and wildcards are refused as
  `InvalidRequest` before any request reaches the service.
- Launch Services must register exactly one installed bundle for the
  identifier. None gives `ApplicationNotFound`; several copies give
  `ApplicationAmbiguous` and list their paths.

## Launch behavior

1. The resolved bundle must still declare the identifier. Its instances are
   processes of the current user whose kernel executable path is the bundle's
   own `CFBundleExecutable`; helpers elsewhere in the bundle, including
   siblings in `Contents/MacOS`, are not instances. One instance is reused
   without contacting Launch Services, so a warm app is not reopened, activated or sent a reopen event.
   The result has `reused_running_instance: true`. Several matches refuse
   with `ApplicationAmbiguous` before anything launches.
2. Otherwise Launch Services opens the bundle with activation off, without
   adding a recent item, without requesting a new instance and without
   accepting a substitute application. A request that races another launch
   therefore attaches to the same process.
3. The returned pid comes from Launch Services and must pass the same
   instance check; otherwise the result is `LaunchIdentityMismatch`.
4. If Launch Services reports nothing within 15 seconds the request fails
   with `LaunchTimedOut`. It is not retried. A user cancellation (for example
   at a first-launch confirmation) is `LaunchCancelled`; other failures are
   `LaunchFailed` with the system's description.

The MCP client never retries `LaunchInstalledApplication` after the request
was written to the service.

## Destination window

The service checks the opt-in on arrival and again once it holds the desktop
lane, so an opt-out made while the request waited prevents the launch. If
another desktop request holds the lane for more than 10 seconds the request
fails with `DesktopBusy` and nothing is launched.

After a successful launch or reuse the service lists windows for up to
10 seconds. A listing still running when the wait ends may finish within a
5-second grace, so the end of the wait never abandons a listing. It needs the set of visible windows owned by the pid to be
non-empty and unchanged across two listings, then exactly one window. It
captures that window by its window id and pid. The AppShot is published (it
becomes the current action snapshot and its artifact is kept) only when the
capture reports the same window id and the requested bundle identifier and a
fresh listing still shows that window as the pid's only visible window,
reporting the same application. A rejected capture is dropped with its
artifact and leaves the previous action snapshot current. Other windows,
including the frontmost one, are never substituted.

Otherwise the launch result stays intact and `diagnostics` carries one
`DestinationAppShotUnavailable` entry whose JSON `details.reason` is:

| `reason` | Meaning |
| --- | --- |
| `no_window` | No visible window from the pid appeared during the wait. |
| `multiple_windows` | More than one visible window, before or after the capture; `window_ids` lists them. |
| `window_unsettled` | The window set was still changing when the wait ended. |
| `capture_failed` | The exact-window capture failed, for example without Screen Recording. |
| `identity_mismatch` | The capture, or the window afterwards, reported another window, owner or application. |
| `capture_unverified` | Windows could not be listed again after the capture. |
| `window_listing_failed` | Windows could not be listed. |

## Visible impact

- A cold launch starts the app in the background. Activation is not requested,
  but some apps activate themselves or show a window over the current one.
- A warm reuse changes nothing on screen.
- `frontmost` reports whether the focused window belongs to the pid after the
  launch. It is absent when the focused window or its owner cannot be
  observed within 5 seconds.

Every stage is bounded: the desktop lane wait 10 s, Launch Services 15 s, the
window wait and grace 15 s, the exact-window capture 50 s, and the closing
ownership and focus reads 5 s together, plus up to three 5 s session resets
after a timed-out read. The MCP client waits 120 s for this request, longer
than its usual 60 s, so a completed launch is not lost to a client read
timeout.

## Source paths

- `crates/sky-cua-macos/src/app_launch.rs` — Launch Services resolution,
  running-instance check, launch and identity verification.
- `crates/sky-cua-service/src/daemon/app_launch.rs` — service opt-in, window
  wait and destination AppShot.
- `crates/sky-cua-client/src/mcp_tools/app_launch.rs` — MCP handler.
- `crates/sky-cua-platform/src/config.rs` — `macos_app_launch` and
  `SKY_CUA_MACOS_APP_LAUNCH`.
- `scripts/probe_mcp_tool_surface.py --launch-surface macos-off|macos-on` —
  stdio surface check.

## Verification

- `just verify-rust`; the `daemon::tests::app_launch` and
  `mcp_tools::tests::macos_desktop_launch_app_*` suites cover the opt-in,
  selectors, warm reuse, window wait, decoys and identity checks with fake
  backends.
- `scripts/test_probe_mcp_tool_surface.py` covers the probe's three launch
  surfaces.
