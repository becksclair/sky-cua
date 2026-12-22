# Grouped MCP Tool Surface

## Status

The canonical grouped surface is shipped. Configurable surface projection was source-verified on 2026-08-07; installed projection proof awaits the next authorized deployment.

## Summary

`sky-cua-client mcp` now advertises one grouped tool surface. There is no
alternate public launch mode for the old names.

## Contract Surface

The machine authorities are:

- `crates/sky-cua-mcp/tests/fixtures/mcp_tool_surface_matrix.json` for exact
  public `tools/list` output across image capability and browser eval
  combinations. It holds each distinct tool once, and every combination lists
  the names of its tools in order. `capture_desktop#2` is a
  second version of `capture_desktop`.
- `crates/sky-cua-mcp/tests/fixtures/mcp_surface_policy_matrix.json` for all
  eight desktop/browser/phone surface combinations and their shared-tool schema
  projection.
- `crates/sky-cua-mcp/tests/fixtures/tool_contract.json` for
  grouped branch mappings, response policy, and the root schema keywords that
  only runtime validation has (`validation_only`). The surface matrix holds the
  annotations and all other schema content.
- `crates/sky-cua-mcp/tests/fixtures/call_cases.json` for minimal
  valid and invalid grouped branch calls.

Grouped response envelopes include `structuredContent.tool`, `branch`, and
`result`. Raw call arguments are validated against the advertised `inputSchema`
before handler dispatch; invalid requests return top-level `isError=true`,
`structuredContent.branch=null`, and `structuredContent.error` before service
dispatch. Branch-exact schemas reject unknown keys and fields from the wrong
surface/operation branch.

## Behavior

The MCP registry is frozen during `initialize`; `tools/list` and `tools/call`
share that registry. Only advertised names are callable; any other name returns
`UnknownTool` before service dispatch. The resolved surface policy is frozen at
the same boundary. Disabled surface-specific names disappear, while `status`,
`list_resources`, `observe`, and `capture_screen` project only enabled branches,
properties, enums, validation, and descriptions. Browser eval availability is
also frozen and requires the browser surface to be enabled.

Installers persist only live launch policy fields through
`mcp-launch-policy.json`: `SKY_CUA_BROWSER_EVAL` and
`SKY_CUA_MODEL_SUPPORTS_IMAGES`. Browse refuses evaluation, ranking and mouse movement even with previous opt-ins. Removed profile state is ignored and not
emitted into new host configs.

## Source Paths

- `crates/sky-cua-mcp/src/mcp_tools/definitions/`
- `crates/sky-cua-mcp/src/mcp_tools.rs`
- `crates/sky-cua-mcp/src/mcp_server.rs`
- `scripts/install_mcp_server.py`
- `scripts/deploy_plugin.py`
- `scripts/probe_mcp_tool_surface.py`
- `skills/computer-use/SKILL.md`
- `skills/browser-use/SKILL.md`
- `skills/phone-use/SKILL.md`

## Verification

Current source verification (2026-08-07):

- `cargo fmt --check && cargo clippy --workspace --all-targets && cargo nextest run` — 1508 Rust tests passed.
- `uv run ruff format --check scripts resources/browser_preflight.py && uv run ruff check scripts resources/browser_preflight.py && uv run basedpyright && uv run pytest` — full Python gate passed after the surface/provisioning changes.
- `python3 scripts/build_plugin.py` — complete local plugin bundle staged successfully.
- Real stdio MCP probes against a private service socket passed for all-enabled, browser-only, desktop+phone, and desktop-only projections; the corresponding advertised counts with default browser eval were 41, 12, 34, and 16.
- A machine-config-only probe with `[surfaces] desktop=true, browser=false, phone=true` exposed 34 tools, `observe(surface=desktop|phone)`, phone-only `capture_screen`, and rejected `browser_input` as `UnknownTool` before service dispatch.
- An all-disabled machine-config probe advertised only `doctor`.

Historical installed-host proof from 2026-06-22 used the then-current 34/35-tool surface, before the later phone content/clipboard/editor/camera/storage tools were added. Android emulator and OpenCode VM acceptance from that release remain valid evidence for the canonical host path, but do not count as installed proof of the new configurable projection. The broader cross-desktop VM matrix remains a release gate for display-specific runtime work.

## Related

- `ROADMAP.md`
