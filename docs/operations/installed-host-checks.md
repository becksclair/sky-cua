# Installed host checks

These checks ran on macOS 27.2.1 using a Darwin arm64 standalone build.
The `sky-cua-client` crate version was `0.3.1`. This report does not
identify the standalone package version.

Use disposable homes and private service sockets for Codex checks. Keep
transcripts and captures outside the checkout.

## Discovery and restart

Set `[surfaces]` in the home's `.config/sky-cua/sky-cua.toml` before installing.
For rows without phone, leave the phone surface on and set `[phone].enabled=false`.
Run the extracted `python3 install.py install` with a conflicting temporary
`SKY_CUA_SURFACES=phone`, then clear it. Register the installed
`bin/sky-cua-client mcp` in Codex.

| Effective surfaces | Sky tools | Codex enabled skills |
| --- | ---: | --- |
| Browser | 10 | browser-use |
| Desktop, browser | 22 | computer-use, browser-use |
| Desktop, phone | 37 | computer-use |
| Desktop, browser, phone | 42 | computer-use, browser-use |

All rows passed twice with new host processes and unchanged machine settings.
Codex 0.177.3 app-server `mcpServerStatus/list` matched the exact names and
shared surface schemas in `scripts/probe_mcp_tool_surface.py`. Check enabled
entries in `skills/list` after forcing a reload.

The Darwin build packaged only the desktop and browser skills. Phone tool
visibility did not establish that a device was attached.

With a string in place of a surface boolean, the client previously exited
before answering and included the offending line in diagnostics. Two
`initialize` requests on one pipe now returned `InvalidPolicy` without the
value. Correcting the file and retrying on that pipe succeeded. A duplicate
initialization returned `AlreadyInitialized`, and `tools/list` matched the row.

## Turns and limits

- **Standalone Codex transport passed.** With a scripted loopback
  Responses provider and a dummy key, one `codex exec --json` turn completed
  both namespaced calls. The Computer Use result contained session presence
  and the Node result returned the requested marker. The test used no
  authenticated model.
- **Linux readback blocked.** The Debian 12 arm64 container lacked a desktop,
  Zenity, a session bus and Codex. Both smokes require an authorized test
  account with `~/.codex/auth.json`. Each copies it into a private temporary
  home. Set `TMPDIR` outside the checkout and dispose of the test directory
  after inspection. On an AT-SPI desktop, run
  `scripts/live_app_server_text_readback_smoke.py` and
  `scripts/live_codex_exec_text_readback_smoke.py` separately. Each must
  observe `stale-readback` and then `verified-readback` on distinct AppShots
  before Zenity returns the replacement. Only synthetic transcript checks
  ran here.
