# MCP runtime boundary

`sky-cua` is primarily an MCP desktop-control runtime. Host-specific packages
such as the Codex plugin should adapt to this boundary rather than own it.

## Runtime entrypoint

The stable host-facing entrypoint is:

```bash
./bin/sky-cua-client mcp
```

That process speaks MCP over stdio and delegates desktop work to the
long-lived service process over platform IPC: a Unix socket on Linux and a
loopback TCP endpoint on Windows. Hosts may launch the client
directly, use a generated MCP config, or wrap it in their own package format.
The stdio reader accepts newline-delimited JSON-RPC and `Content-Length`
framing with one 64 MiB frame limit. Oversized lines, headers, and declared
payloads are rejected before unbounded accumulation or payload allocation.

The service can also be run directly for debugging:

```bash
./bin/sky-cua-service daemon
```

See [daemon logs](../operations/daemon-logs.md) for per-endpoint logs and rotation.

For local operator triage without an MCP host, `sky-cua-client` also exposes a
JSON-first CLI surface over the same service requests:

```bash
./bin/sky-cua-client health
./bin/sky-cua-client doctor
./bin/sky-cua-client list-apps
./bin/sky-cua-client list-windows
./bin/sky-cua-client focused-window
./bin/sky-cua-client get-app-state --detail compact --capture-screen if-changed
./bin/sky-cua-client get-app-state --app-id org.kde.kate --detail full --capture-screen never
```

These commands pretty-print JSON to stdout and exit non-zero for service
errors, degraded discovery responses, or setup reports that are still not
ready.

Linux bundles may also include a browser preflight wrapper:

```bash
./bin/sky-cua-browser-preflight --codex-home ~/.codex
```

That wrapper is a Codex Desktop adapter helper, not part of the portable MCP
runtime. It syncs the OpenAI-bundled `chrome` and `browser-use` plugins plus the
`computer-use` compatibility entry into the local Codex bundled marketplace
cache and writes Chromium-family native-host manifests.

## Required host responsibilities

A host adapter should provide:

- an MCP server registration that launches `sky-cua-client mcp`
- a working directory or absolute binary path that resolves `bin/sky-cua-client`
- the desktop/session environment needed by the Linux backend, including
  `DBUS_SESSION_BUS_ADDRESS`, `DISPLAY`, `WAYLAND_DISPLAY`,
  `XDG_CURRENT_DESKTOP`, `XDG_RUNTIME_DIR`, and `XDG_SESSION_TYPE` when present
- on Windows, a direct `.exe` launch is preferred; `SKY_CUA_SERVICE_TCP_ADDR`
  may be set to isolate the service loopback endpoint for tests
- access to the workflow guidance in `skills/computer-use/` and `skills/browser-use/`
- access to app-specific guidance packaged from `resources/app-instructions/`

Codex satisfies this through `.codex-plugin/plugin.json` plus `.mcp.json`.
Other hosts, including OpenCode, should map their own install and instruction
mechanisms onto the same pieces.

Linux detached launches are now repaired defensively at runtime, so a host that
fails to forward those variables is no longer automatically fatal. The client
normalizes `PATH`, probes `/run/user/<uid>`, X11 sockets, logind, and the
systemd user manager before spawning `sky-cua-service`; the Linux service then
hydrates the same session state again before probing portals, AT-SPI, KWin, and
other desktop backends. The repair is observable through `doctor.session_env`,
the `SessionEnvRepaired` diagnostic, and desktop resource diagnostics. This is a
recovery path, not a reason for host adapters to omit the environment allowlist.

For Codex Desktop compatibility, the shipped plugin presents one active
`computer-use` MCP server while still launching the `sky-cua-client mcp`
runtime. Browser Use remains a companion integration: the adapter syncs
OpenAI-bundled `chrome` and `browser-use` resources and enables their plugin
ids. On Linux, the adapter also enables `computer-use@openai-bundled` as the
single Computer Use plugin id when its `.mcp.json` points at the installed
sky-cua payload; `sky-cua@local` stays disabled as a payload carrier. Other MCP
hosts do not need these Codex bundled plugin cache steps.

See [plugin release](../operations/plugin-release.md) for packaging and installation.

## Machine configuration

Per-machine runtime settings live in one TOML file rather than in every MCP
host registration's environment:

- Linux/macOS: `$XDG_CONFIG_HOME/sky-cua/sky-cua.toml`
  (default `~/.config/sky-cua/sky-cua.toml`)
- Windows: `%APPDATA%\sky-cua\sky-cua.toml`

Supported keys:

```toml
# Chrome-family browser selection: brave, chrome, chromium, or all.
# Unset probes every Chrome-family browser.
browser = "brave"

# Agent-facing MCP surfaces. Each field defaults to true when omitted.
[surfaces]
desktop = true
browser = true
phone = true
```

The surface policy is frozen when an MCP session initializes. The `[surfaces]`
table is strict: misspelled or unknown surface keys are configuration errors
rather than silently falling back to enabled. A disabled surface is removed from
`tools/list`; shared tools such as `status`,
`list_resources`, `observe`, and `capture_screen` also remove that surface's
branches and fields. `capture_screen` disappears entirely when both browser and
phone are disabled. `[phone].enabled = false` also disables the phone MCP
surface.

Environment variables stay per-process overrides on top of the file:
`SKY_CUA_BROWSER` beats the file's `browser`, `SKY_CUA_SURFACES` is an exact
comma-separated temporary surface allowlist (for example `browser` or
`desktop,phone`), and `SKY_CUA_CONFIG_PATH` relocates the file itself (tests,
fixtures). Provisioning deliberately ignores `SKY_CUA_SURFACES` and projects
skills only from the durable machine file. Browser selection is read on use,
so browser changes apply without restarting the daemon. Longer-lived subsystem
managers can resolve their own config at construction time; for example,
phone-use changes apply after reconnecting/restarting the runtime that owns the
phone manager. Unknown keys are tolerated for forward compatibility; an
unparseable file surfaces as a
`MachineConfigInvalid` diagnostic instead of being silently ignored.

## MCP tool surface

Query `tools/list` after initialization for the effective schemas and approval
annotations. The [surface matrices](../features/mcp-tool-surface.md) pin the
supported projections and [browser behavior](../features/browser-mcp-tools.md)
covers tab ownership and input. Approval hints affect what a host may execute
without confirmation, including input that can trigger arbitrary app actions.

`doctor` includes Linux `session_env` repair details when the runtime had to
recover detached desktop state. `repaired` records which keys were filled and
from which source, `path_changed` reports whether `PATH` was normalized, and
`final_path` records the effective path after repair. Tool text summaries and
snapshot/list diagnostics may include `SessionEnvRepaired`; treat that as
useful context that the runtime recovered, not as an error by itself.

Desktop action tools accept the `appshot_id` and action `snapshot_id` from the
latest `observe(surface="desktop")`. A `capture_desktop` snapshot id is rejected,
and any later capture or observation makes the earlier one stale. With an
observation that includes capture metadata, explicit coordinates are screenshot
pixels from that image. A structure-only
desktop observation snapshot id still scopes `element_index` lookups, but
cannot translate screenshot pixels. Without capture metadata, supported
coordinate actions use the current screen coordinate space exposed by the active
input backend.
Desktop snapshots may be cropped to a window or one display; callers should
always pass the matching `snapshot_id` so the backend can translate screenshot
pixels through `capture.logical_rect` and the backend-specific source rect.

`observe(surface="desktop")` elements may include readback fields when the
backend can prove them. On Linux, focused or editable AT-SPI Text controls can populate
`ElementNode.value` and `text.content` with the current text, including a known
empty string. AT-SPI Value controls can populate `numeric_value` and use a
short value summary. Password/protected controls suppress content and leave
`value` absent even if AT-SPI exposes data. Compact snapshots intentionally
preserve `value`, `text`, `numeric_value`, and `supports_editable_text` so
agents can verify text entry without switching back to full detail.

For display selection, use the IDs reported in `environment.displays`.
[Linux architecture](linux-architecture.md) covers coordinate mapping.

## Adapter verification

[Direct smoke checks](../operations/isolated-daemon-smokes.md) isolate
runtime failures. [VM checks](../operations/gui-desktop-test-harness.md)
also exercise host registration and the agent's interpretation of results.

OpenCode validates `tools/list.nextCursor` strictly: omit `nextCursor` when
there is no cursor instead of sending `null`. OpenCode also exposes the text
content of tool results prominently, so keep `content[].text` useful even when
the full structured payload is present.

## Portability notes

Keep new behavior behind the MCP tool contract and shared resources whenever
possible. Avoid putting core behavior in Codex-only prompts, app-server
harnesses, or plugin metadata. If host-specific wording is needed, put it under
an adapter-specific file and keep the shared workflow guidance neutral.

Do not make Chrome/Browser Use packaging behavior a dependency of the core MCP
runtime. The native-host and bundled-plugin cache work is an adapter layer for
Chrome-family browser access. First-class browser MCP behavior is exposed
through the shared browser tool contract; `user_chrome` is the only browser
target, and the managed/isolated browser lifecycle was retired and removed from
the wire contract.
