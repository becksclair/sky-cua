# Installed host checks

These observations cover the Sky CUA 0.3.1 Darwin arm64 standalone build on
macOS 27.2.1. Use a disposable home per row, an empty Codex home, an isolated
Hermes installation without a project `.env`, and private service sockets.
Keep transcripts and captures outside the checkout.

## Discovery and restart

Set `[surfaces]` in the home's `.config/sky-cua/sky-cua.toml` before installing.
For rows without phone, leave the phone surface on and set `[phone].enabled=false`.
Run the extracted `python3 install.py install` with a conflicting temporary
`SKY_CUA_SURFACES=phone`, then clear it. Register the installed
`bin/sky-cua-client mcp` in Codex and use the explicit `install_hermes` adapter
for Hermes. The standalone installer leaves MCP registration to the host.

| Effective surfaces | Sky tools | Codex enabled skills | Hermes enabled skills |
| --- | ---: | --- | --- |
| Browser | 10 | browser-use | browser-use |
| Desktop, browser | 22 | computer-use, browser-use | computer-use, browser-use |
| Desktop, phone | 37 | computer-use | computer-use, phone-use |
| Desktop, browser, phone | 42 | computer-use, browser-use | computer-use, browser-use, phone-use |

All rows passed twice with new host processes and unchanged machine settings.
Codex 0.177.3 app-server `mcpServerStatus/list` matched the exact names and
shared surface schemas in `scripts/probe_mcp_tool_surface.py`. Check enabled
entries in `skills/list` after forcing a reload. Hermes `mcp test sky_cua`
returned the same counts, `mcp test node_repl` returned three tools and
`skills list --enabled-only` showed the listed skills. Darwin packages only
the desktop and browser skills. The targeted Hermes adapter also projects the
phone skill from the source checkout. Tool visibility alone says nothing
about an attached device.

With a string in place of a surface boolean, the client previously exited
before answering and included the offending line in diagnostics. Two
`initialize` requests on one pipe now returned `InvalidPolicy` without the
value. Correcting the file and retrying on that pipe succeeded. A duplicate
initialization returned `AlreadyInitialized`, and `tools/list` matched the row.

## Turns and limits

- **Hermes transport passed with a scripted provider.** The installed launcher
  reported 0.23.0+1274.g2e09617. Its isolated runtime reported an unknown
  version dated 2026.9.24. The CLI, agent and MCP tool sources matched.
  For this direct-call test, set `tools.tool_search.enabled` to `"off"` in
  the disposable profile. Pass `--artifact-dir` pointing to a private path
  outside the checkout when running `scripts/live_hermes_mcp_smoke.py`.
  The loopback provider requested
  `status(component=session_presence)` and `node_repl.js`. The two successful
  stream results matched the call IDs. The UUID in the Node result matched
  the newly written file and final answer. Authenticated model selection
  remains unverified.
- **OpenClaw native turn blocked.** OpenClaw and its officially installed
  Codex plugin 2026.12.10 on Node 26.15.0 registered the Codex harness.
  `openclaw mcp probe --json` found 22 Computer Use tools and three Node
  tools with no diagnostics. With the runtime pinned to Codex and fallbacks
  empty, the harness rejected `qa/qa-test` and logged no next candidate.
  It also rejected the loopback route for `openai/gpt-6-astra` before any
  Responses request. A supported authenticated route is still needed to
  verify the effective provider, model, session and both calls.
- **Standalone Codex transport passed separately.** With a scripted loopback
  Responses provider and a dummy key, one `codex exec --json` turn completed
  both namespaced calls. The Computer Use result contained session presence
  and the Node result returned the requested marker. This bypassed OpenClaw
  and exercised no authenticated model.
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
