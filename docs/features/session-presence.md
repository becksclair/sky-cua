# Session presence

## Status

Shipped. Linux unlock and lock/suspend inhibition, the shared contract, daemon
lifecycle, MCP tools, CLI surfaces, and Windows power-request inhibition are
all implemented. Last verified: 2026-06-12 (live KDE Plasma 6 Wayland
lock/unlock/inhibit/decay cycle; Windows power requests observed in
`powercfg /requests` on a Windows 11 host). macOS idle display and system
sleep assertions verified 2026-12-13 against `pmset -g assertions` by daemon
PID in a disposable Sky Box guest. Other targets report unsupported status.

## Summary

Session presence lets a remote agent deliberately prepare an interactive
desktop session before operating it. On supported Linux desktops it can unlock
the current logind session, block automatic screen lock, block suspend, and
release those holds after the daemon has been idle long enough.

## Contract surface

Platform model in `crates/sky-cua-platform/src/model.rs`:

- `SessionPresenceIntent` carries `unlock`, `inhibit_lock`, and
  `inhibit_suspend`.
- `SessionPresenceStatus` returns `backend`, `supported`,
  `unlock_supported`, `locked`, `lock_inhibited`, `suspend_inhibited`, and
  `detail`.
- `DoctorSessionPresenceReport` returns `backend` plus four `DoctorCheck`
  fields: `unlock`, `inhibit_lock`, `inhibit_suspend`, and
  `lock_state_readable`.
- `DoctorReadiness` includes `can_inhibit_presence` and
  `can_unlock_session`.
- `DoctorReport.session_presence` is optional. Direct status defaults use
  `SessionPresenceStatus::unsupported("none")`; backends that emit an
  unsupported doctor report use `DoctorSessionPresenceReport::unsupported`.
- `ServiceRequest::SessionPresence` carries `SessionPresenceAction::Ensure`,
  `Release { relock }`, or `Status`; `ServiceResponse::SessionPresence`
  carries the status.

MCP tools in `crates/sky-cua-mcp/src/mcp_tools/definitions.rs`:

| Tool | Arguments | Behavior |
| --- | --- | --- |
| `hold_session` | `unlock` default `false`; `inhibit_lock` default `true`; `inhibit_suspend` default `true` | Ensures the requested holds through the daemon. |
| `unlock_session` | `inhibit_lock` default `true`; `inhibit_suspend` default `true` | Ensures presence with `unlock` forced to `true`. |
| `release_session` | `relock` default `false` | Releases held inhibitors and optionally requests a session lock. |
| `session_presence_status` | none | Reports current backend support and held state. |

CLI surfaces:

| Binary | Command | Notes |
| --- | --- | --- |
| `sky-cua-client` | `session-presence ensure|hold [--unlock|--no-unlock] [--inhibit-lock|--no-inhibit-lock] [--inhibit-suspend|--no-inhibit-suspend]` | Sends a persistent ensure request to the long-lived daemon. |
| `sky-cua-client` | `session-presence release [--relock|--no-relock]` | Releases the daemon-held resources; release defaults to `--no-relock`. |
| `sky-cua-client` | `session-presence status` | Reports daemon status as JSON. |
| `sky-cua-service` | `session-presence ensure|hold|release|status` with the same flags | Operates on a direct backend instance. A direct `ensure` holds resources only for that process lifetime. |

Automatic daemon configuration in `crates/sky-cua-service/src/daemon.rs`:

| Environment variable | Default | Meaning |
| --- | --- | --- |
| `SKY_CUA_PRESENCE_ENABLED` | `false` | Enables automatic presence acquisition before desktop-affecting requests and idle watchdog release. |
| `SKY_CUA_PRESENCE_IDLE_RELEASE_SECS` | `90` | Idle duration before the watchdog releases a held session. Invalid or unset values use the default. |
| `SKY_CUA_PRESENCE_UNLOCK` | `true` | Whether automatic acquisition requests unlock. |
| `SKY_CUA_PRESENCE_RELOCK` | `true` | Whether automatic idle release requests a lock after releasing inhibitors. |
| `SKY_CUA_PRESENCE_INHIBIT_LOCK` | `true` | Whether automatic acquisition holds the desktop lock/screensaver inhibitor. |
| `SKY_CUA_PRESENCE_INHIBIT_SUSPEND` | `true` | Whether automatic acquisition holds the system suspend inhibitor. |

Boolean env parsing accepts `1`, `true`, `yes`, and `on` as true, and `0`,
`false`, `no`, and `off` as false. Unknown values fall back to the default.
`SKY_CUA_PRESENCE_ENABLED` is a hard gate for state-changing requests: when it
is off, the daemon rejects explicit `Ensure` and `Release` session-presence
requests (MCP tools and CLI alike) with `ActionUnsupportedForEnvironment`, so
no local socket client can unlock or inhibit the desktop while the feature is
disabled. `Status` requests remain available and report support honestly. `.mcp.json`, `scripts/install_mcp_server.py`, and
`resources/browser_preflight.py` include the six `SKY_CUA_PRESENCE_*` names in
the installed MCP env allowlists so host-launched clients can forward the
opt-in.

The compiled daemon default is `false`, but the installer's `McpLaunchPolicy`
emits `SKY_CUA_PRESENCE_ENABLED=1` into every deployed host's MCP env block
(OpenCode, Claude Code/Desktop, Pi, and the
generated `.mcp.json`). So a normally installed sky-cua host has automatic
presence **on by default** — the agent can drive a desktop that idle-locked
mid-session instead of going blind against the lock screen. Pass
`--presence off` at install time (or set `SKY_CUA_PRESENCE_ENABLED=0` in the
host env block) to keep a deployed host opt-out.

Per-platform capability matrix:

| Platform | Backend name | Unlock | Lock inhibit | Suspend inhibit | Status |
| --- | --- | --- | --- | --- | --- |
| Linux with systemd-logind and `org.freedesktop.ScreenSaver` | `systemd-logind+screensaver` | Supported through logind `UnlockSession` when `LockedHint` is readable | Supported through the session-bus ScreenSaver inhibitor | Supported through a system-bus logind `sleep` fd inhibitor | Shipped on this branch |
| Windows | `windows-power-request` | Unsupported; Windows has `LockWorkstation` but no equivalent user-session unlock API | Supported through `PowerRequestDisplayRequired` (fails honestly in sessions with no interactive display) | Supported through `PowerRequestSystemRequired` and `PowerRequestExecutionRequired` | Shipped |
| macOS | `macos-power-assertion` | Unsupported; macOS has no supported unlock API, and relock and lock-state reads are not implemented | `PreventUserIdleDisplaySleep` assertion: prevents idle display sleep only, not a manual or policy lock | `PreventUserIdleSystemSleep` assertion: prevents idle system sleep only | Shipped |
| Other targets | `none` | Unsupported | Unsupported | Unsupported | Default unsupported backend |

## Behavior

The explicit tools and CLI commands are direct control surfaces. `hold_session`
can request unlock and either inhibitor; `unlock_session` always requests
unlock first. When an unlock is requested against a session whose `LockedHint`
is true, the Linux backend does not return the moment logind accepts
`UnlockSession` — kscreenlocker drops the lock and the compositor un-occludes
windows asynchronously, so a browser or desktop op dispatched immediately after
would still race a frozen, occluded render process (observed as a CDP
`Page.enable` timeout on browser tabs). Instead it polls `LockedHint` until the
lock clears, bounded to ~2.5s, so the next op sees a live surface; if the lock
does not clear in time it proceeds anyway and the status detail records that.
`release_session` drops inhibitors and locks only when `relock`
is true; `session_presence_status` is read-only. Responses always use
`SessionPresenceStatus` so callers can branch on structured fields instead of
parsing text.

The automatic daemon lifecycle is gated on `SKY_CUA_PRESENCE_ENABLED` (compiled
default off, but the installer sets it on for deployed hosts as noted above).
When it is true, `ServiceDaemon::handle` tries to acquire
presence before desktop-affecting requests. Health, doctor,
`agent_cursor_status`, explicit session-presence requests, browser status,
browser tab listing, browser operation cancellation and client disconnect
notices (sent on a graceful MCP EOF) do not trigger the automatic hold.

The daemon serializes every ensure and release behind one hold lock and
records whether it owns a hold and whether that hold covers the configured
intent. Concurrent requests acquire once. When the backend reports a
requested resource as not held (a partial failure), the next desktop request
retries with `unlock` cleared, so a retry never replays an unlock over a lock
the user applied meanwhile. An explicit `Ensure` defines the hold until
release: automatic requests neither widen nor retry it, and a status read
never changes it. A release that leaves a resource held keeps the hold owned,
so the watchdog retries it.

`spawn_session_presence_watchdog` releases after
`SKY_CUA_PRESENCE_IDLE_RELEASE_SECS` without presence activity. Activity means
a request that triggers the automatic hold or an explicit `Ensure`; a guard
keeps the watchdog off while such a request runs, including a long desktop
task, and restarts the idle window when it ends or is dropped. Health,
doctor and status polls do not extend a hold. The watchdog checks idleness
under the hold lock, so a request that starts during release either blocks the
release or re-acquires after it.

On Linux, `SessionPresenceManager` owns the live OS resources. Unlock and
re-lock use the caller's resolved logind session id and the system-bus
`org.freedesktop.login1.Manager` `UnlockSession` and `LockSession` methods.
Suspend inhibition holds the fd returned by
`org.freedesktop.login1.Manager.Inhibit("sleep", "sky-cua",
"automation session active", "block")`. Lock inhibition holds a session-bus
connection plus the cookie returned by
`org.freedesktop.ScreenSaver.Inhibit("sky-cua", "automation session active")`,
then releases it with `UnInhibit(cookie)`.

The KDE distinction is load-bearing: Plasma's screen locker is blocked by the
session-bus `org.freedesktop.ScreenSaver` inhibitor, while suspend is blocked
by the system-bus logind `sleep` fd inhibitor. A logind idle inhibitor alone
does not block KDE auto-lock.

On macOS, `PowerAssertionManager` in
`crates/sky-cua-macos/src/power_assertions.rs` owns one slot per assertion.
`inhibit_lock` maps to `PreventUserIdleDisplaySleep` and `inhibit_suspend` to
`PreventUserIdleSystemSleep`, each created with
`IOPMAssertionCreateWithName` and the name `sky-cua desktop task active`.
Ensure is additive and creates only missing assertions; a failure in one slot
keeps the other. Release drops every assertion, and a failed
`IOPMAssertionRelease` keeps its id and reports it as still held. Status reads
in-memory state without calling IOKit. Doctor is read-only too: it reports both
inhibitors as available (assertions need no privacy grant) unless the last
attempt on that slot failed, and reports unlock and lock-state reads as
unsupported. A requested unlock or relock is skipped and named in `detail`.
powerd drops a process's assertions when it exits, so a crashed or restarted
daemon leaves none behind; a restarted daemon starts with nothing held.

The display assertion keeps the display awake while idle. It is not a lock
inhibitor: it does not prevent a manual lock (menu, shortcut or hot corner), a
configuration profile lock policy, lid close or a user switch, and sky-cua does
not verify whether the screen saver honors it. sky-cua does not change any
power or lock setting. The
system assertion does not override lid close, low battery or an explicit
sleep. A shared `lock_inhibited = true` on macOS therefore means only that the
idle display sleep assertion is held.

Linux `doctor` derives readiness from the structured report:
`can_inhibit_presence` is true when either `inhibit_lock` or
`inhibit_suspend` is ok, and `can_unlock_session` is true when both `unlock`
and `lock_state_readable` are ok.

### Sleeping displays

A display that the desktop put to sleep still answers a capture, with a picture
that is all black. Before a request that looks at the Linux desktop or sends
input to it, the daemon asks the compositor for the power state of its outputs.
If all of them are asleep, it turns them on and continues once the compositor
reports them on. While one output is on, the others stay as they are, because
someone turned them off. This does not depend on `SKY_CUA_PRESENCE_ENABLED`.
`background_only` work, sequences, launches, listing requests, browser work and
phone work never wake a display.

- KWin: `org_kde_kwin_dpms_manager`.
- Compositors with `zwlr_output_power_manager_v1`: that protocol.
- X11 sessions and other compositors tell nothing, so nothing is done. Work on
  an X11 display leaves the outputs of an inherited `WAYLAND_DISPLAY` alone.

After a wake the daemon reports user activity through
`org.freedesktop.ScreenSaver`. On a desktop that ties its idle timer to that
service, as KDE does, the timer starts over and the display goes back to sleep on
the owner's own schedule. If every output stays asleep, the request fails with
`CaptureFrameBlank`. The wait counts against the deadline of the request, and a
cancelled request does not wait for it.

## Source paths

- `crates/sky-cua-platform/src/model.rs` and
  `crates/sky-cua-platform/src/model/service.rs` - shared model and service
  variants
- `crates/sky-cua-platform/src/backend.rs` - default unsupported trait methods
- `crates/sky-cua-linux/src/session_presence/` - Linux logind and ScreenSaver
  manager
- `crates/sky-cua-linux/src/display_power.rs` - state and wake of the outputs
- `crates/sky-cua-linux/src/backend.rs` and
  `crates/sky-cua-linux/src/doctor.rs` - Linux backend delegation and doctor
  readiness
- `crates/sky-cua-macos/src/power_assertions.rs` - macOS IOKit power
  assertion manager; `crates/sky-cua-macos/src/backend.rs` wires it into the
  backend and doctor
- `crates/sky-cua-service/src/daemon/session_presence.rs` and
  `crates/sky-cua-service/src/ipc_server.rs` - env-gated lifecycle, activity
  tracking and idle watchdog
- `crates/sky-cua-service/src/main.rs` - direct service CLI
- `.mcp.json`, `resources/browser_preflight.py`, and
  `scripts/install_mcp_server.py` - installed host env allowlists
- `crates/sky-cua-mcp/src/mcp_tools.rs`,
  `crates/sky-cua-mcp/src/mcp_tools/definitions.rs`, and
  `crates/sky-cua-client/src/operator_cli.rs` - MCP tools and operator CLI
- `skills/computer-use/SKILL.md` - runtime agent guidance for remote launch
  sessions

## Verification

Live status check

```bash
cargo run -p sky-cua-service -- session-presence status
```

The accepted Linux status used `backend = "systemd-logind+screensaver"`,
`supported = true`, `unlock_supported = true`, `locked = false`, and both
inhibitors released. Live lock, unlock, re-lock, and aggressive idle-timeout
flows were reserved for the orchestrator because the implementation worker was
not allowed to lock or unlock the active desktop session.

macOS guest check

```bash
~/.agents/skills/sky-box/scripts/sky-box test -- presence
```

`scripts/macos_qa/presence.py` starts the real daemon with presence enabled
and the remaining defaults, then compares every response with an independent
`pmset -g assertions` listing for the daemon PID: none before any request or
after status and doctor; both assertions once (not duplicated) for repeated
CLI holds; one for a display-only hold, which a later full hold widens; none
after release, including `--relock`, which is skipped; MCP hold, status and
release; automatic acquisition on a desktop request and release after the idle
window while status and health polls continue; none after SIGKILL or SIGTERM;
and none for a restarted daemon until it holds again. It also checks that a
disabled daemon refuses and never asserts, the direct service CLI status, and
that `open -n -g` forwards the caller's environment to the launched app, which
the installed Launch Services daemon path depends on. Hardware display and
system sleep are not observable in the guest VM and are not claimed.

## Known limitations

- The automatic lifecycle is opt-in through `SKY_CUA_PRESENCE_ENABLED`; default
  behavior remains unchanged.
- The Linux implementation depends on systemd-logind and a session-bus
  `org.freedesktop.ScreenSaver` owner for full capability.
- Windows uses the `windows-power-request` backend, with inhibition only and
  no unlock support. `PowerRequestDisplayRequired` fails with
  `ERROR_NOT_SUPPORTED` in sessions without an interactive display (for
  example SSH service sessions); the failure is reported in `detail` and does
  not abort the other holds.
- macOS holds idle display and system sleep assertions only. It cannot unlock,
  relock or read the lock state, and a held display assertion does not prevent
  a manual or policy lock. Real hardware sleep behavior has not been observed;
  the guest proof covers the assertions powerd records.
- The installed macOS client starts the daemon through `open -n -g`, which
  forwards the client's environment, so the `SKY_CUA_PRESENCE_*` values apply
  when that client starts the daemon. A daemon that is already running keeps
  the values it started with; restart it to change them.
- Other targets report unsupported status.
- Explicit `sky-cua-service session-presence ensure` is useful for status and
  manual diagnostics, but a direct process cannot persist inhibitors after it
  exits; use the client/operator path for daemon-held resources.

## Related

- ROADMAP entry: [`ROADMAP.md`](../../ROADMAP.md) under "Linux desktop parity"
- Research notes: [`docs/research/2026-06-kde-session-unlock-and-inhibition.md`](../research/2026-06-kde-session-unlock-and-inhibition.md)
