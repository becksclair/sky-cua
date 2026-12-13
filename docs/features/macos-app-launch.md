# macOS application launch

`desktop_launch_app` opens or reuses one installed app in the user's shared
Mac session. It returns the app's PID and a destination AppShot when Sky can
identify and capture a single window. The [Linux isolated desktop](isolated-xpra-desktop.md)
keeps its existing command and argument contract.

## Enable the tool

Launch is off by default. To enable it, add this top-level key to the machine
configuration and start a new MCP session.

```toml
# ~/.config/sky-cua/sky-cua.toml
macos_app_launch = true
```

The client omits the tool from discovery when disabled. A direct call then
returns `MacosAppLaunchDisabled`. Both the client and the service recheck
the setting at invocation. The service checks it again after waiting for
the desktop. Setting the key to `false` also stops queued launches in
sessions that previously advertised the tool. A missing, unreadable or
malformed configuration cannot authorize a launch.

`SKY_CUA_MACOS_APP_LAUNCH=0` vetoes launch for a process. Values of
`off`, `false`, `no` and unrecognized values also disable it. The environment
alone cannot enable this tool. A running service keeps its own environment.

## Select an application

Pass exactly one argument, such as `{"bundle_id":"com.apple.TextEdit"}`.
The identifier must contain at least two nonempty segments separated by
dots, with at most 255 bytes in total. Segments accept ASCII letters,
digits, hyphens and underscores. The client rejects `command`, `args`,
paths, URLs, whitespace and wildcards with `InvalidRequest`.

Launch Services must resolve the identifier to exactly one registered app
bundle that still declares that identifier. Sky returns `ApplicationNotFound`
if no copy is registered. Multiple copies return `ApplicationAmbiguous` with
the conflicting paths.

## Process identity and activation

Sky looks for the bundle's main executable (`CFBundleExecutable`) among
processes owned by the current user. A helper sharing the app's
`Contents/MacOS` directory does not qualify.

- One running instance returns its PID and `reused_running_instance: true`.
  Sky sends no reopen or activation request. Multiple running instances
  return `ApplicationAmbiguous`.
- For a cold launch, Sky asks Launch Services to open the app without
  activation, a recent item, a forced new instance or app substitution.
  An app can still activate itself or show a window. Sky verifies the
  returned PID against the same executable and owner before reporting it.
  A mismatch returns `LaunchIdentityMismatch`.
- The MCP result's `frontmost` field reports whether the focused window
  belongs to the returned PID. The field is `null` if Sky cannot establish
  ownership. Transient focus changes may occur before this measurement.

A busy desktop can delay launch for up to 10 seconds. `DesktopBusy` means
nothing was launched. Launch Services cancellation returns `LaunchCancelled`.
Other launch errors return `LaunchFailed`. A missing completion after
15 seconds returns `LaunchTimedOut`. The app may still start. Check
`list_apps` before issuing another launch. The client never retries a
launch after writing the request.

## Destination window

Sky waits up to 10 seconds for two consecutive listings with the same set
of visible windows owned by the PID. An in-flight listing gets up to
5 seconds of grace. A failed listing breaks the sequence.

Only a single candidate is eligible. Sky captures it by window ID and PID,
checks the AppShot's window ID and application identifier, and verifies
ownership and uniqueness with a fresh listing. A rejected capture leaves
the previous action snapshot current and discards the new image. Sky
never substitutes the frontmost window.

Capture uses the desktop request deadline (50 seconds by default).
The final ownership and focus checks share 5 seconds. The client allows
120 seconds for the reply, including time for session recovery.

A successful launch retains its PID even when capture fails.
`DestinationAppShotUnavailable` in `diagnostics` includes a JSON
`details.reason` that explains the missing AppShot.

| Reason | Meaning |
| --- | --- |
| `no_window` | No visible window appeared during the wait. |
| `multiple_windows` | Multiple windows were visible before or after capture. See `window_ids`. |
| `window_unsettled` | The window set failed to stabilize. |
| `window_listing_failed` | Sky could not list the windows. |
| `capture_failed` | Exact capture failed, for example when Screen Recording was denied. |
| `identity_mismatch` | The window closed or its ID, owner or app failed verification. |
| `capture_unverified` | Sky could not repeat the ownership check after capture. |

## Verification

- `just verify-rust` covers the tool schema, policy changes, a real helper
  process, native cancellation errors, ambiguous windows, expired waits and
  rejected captures.
- `scripts/test_probe_mcp_tool_surface.py` covers the `macos-off`,
  `macos-on` and `linux-isolated` discovery profiles.
- `just verify-macos-smokes launch` runs the installed client and service
  in a disposable Sky Box guest. The fixture logs process starts and button
  presses independently. The suite also checks the foreground app and window
  IDs using the window server. It requires the standalone Darwin build inputs.
  Without Screen Recording or Accessibility, the action check reports
  `BLOCKED` and the suite exits unsuccessfully. After granting only the
  installed Sky CUA Service the required permissions in an authorized guest,
  rerun the same build on that lease. The suite restarts the service and
  checks effective permissions before acting.
