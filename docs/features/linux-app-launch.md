# Linux application launch

`LaunchInstalledApplication` opens one installed app in the user's desktop
session and waits for its window. The request's `bundle_id` field carries the
name of the app's desktop entry, such as `brave-browser-nightly` or
`org.kde.kcalc`, with or without `.desktop`. It accepts no paths, commands or
arguments and needs no opt-in.

This is a service request. The `desktop_launch_app` MCP tool keeps launching
into the [isolated desktop](isolated-xpra-desktop.md) by command. On macOS the
same request opens an [app by bundle identifier](macos-app-launch.md).

## Which app opens

Sky reads the entry from the application folders of the user's systemd
manager, the user's own folder first. The service's own `HOME` and
`XDG_DATA_HOME` don't matter. Some apps install a second entry outside the menu,
such as `com.brave.Browser.nightly`. It counts as the one in the menu with the
same `Name` and `Icon`.

If a window already reports the entry's name, or else its `StartupWMClass`, Sky
returns that window's PID with `reused_running_instance: true` and starts
nothing. When only the class matches and another app in the menu uses the same
one, or the open window has no PID, Sky can't tell whose it is. It then returns
`ApplicationAmbiguous` and starts nothing. A focused window wins over a visible one, a visible one over a minimized
one. If the app has only minimized windows, Sky brings one back. If the
compositor doesn't list its windows, Sky starts nothing, since the app may be
open already. On Wayland a list from XWayland alone isn't enough.

## How it starts

The user's systemd manager runs the entry's `Exec` line as a transient service
in `app.slice`. The app gets the desktop session's environment and none of the
limits of the process that asked for it. It keeps running when the Sky service
or its caller ends. Without a systemd user manager, and inside the isolated
desktop, the request returns `ActionUnsupportedForEnvironment`.

Sky waits up to 20 seconds for a window and never starts the app a second
time. The reply then follows the same rules as on macOS for the destination
AppShot.

| Code | Meaning |
|---|---|
| `InvalidRequest` | The name is a path, empty or malformed |
| `ApplicationNotFound` | No application folder has the entry, or it is hidden |
| `ApplicationUnsupported` | The entry is a link, needs a terminal or has no usable `Exec` |
| `ApplicationAmbiguous` | An open window may be this app's, and nothing was started |
| `ApplicationLaunchFailed` | systemd could not run the program |
| `ApplicationLaunchUncertain` | systemd did not confirm the start in time |
| `ApplicationWindowMissing` | The app started, but no window of its own appeared in time |
