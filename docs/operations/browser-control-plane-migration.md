# Upgrade external browser control

Linux and Apple Silicon use [OpenCode Browse](../features/opencode-browse.md).
The separate in-app browser remains owned by the host application.

1. Save your existing Sky settings and previous package. Return lent tabs
   and finish active work before restarting Sky. An upgrade only replaces
   Sky files. It does not uninstall browser software, change pairings,
   remove profiles or clean up old user registrations.
2. Install the matching archive. On Linux, configure Browse directly in
   `[browser_control]` using the [Linux example](#linux-example).
   Use an existing pairing and supply the CLI path, paired id and display
   name. Keep private keys out of the config. No macOS setup is required.
3. Remove the old top-level `browser` selector and its per-process override
   `SKY_CUA_BROWSER`. Set `mode = "browse"` or omit mode. Remove old
   `SKY_CUA_BROWSER_CONTROL_MODE` overrides from the launcher and MCP host.
   The former `legacy`, `hybrid` and `strict` values fail validation when
   browser tools are enabled. For desktop-only use, disable the browser
   surface in `[surfaces]` or use `SKY_CUA_SURFACES=desktop`.
4. Restart the service and clients. Verify `status(component="browser")`
   reports `opencode_browse` and the expected profile before opening a tab.
   Restart after changing the profile or CLI in place, even if the config
   and socket paths stay the same. A client will refuse a stale selection
   and leave the shared service running for you to restart.
   For JS, pass the matching absolute `SKY_CUA_CODEX_BROWSER_SOCKET_PATH`
   through the trusted host. A stale service, a missing CLI, an unexpected
   pairing or a disconnected browser requires correcting that setup.
   Never auto-pair or switch to another profile. Check [recovery](../features/opencode-browse.md#upgrade-and-rollback)
   before reverting to your saved package and settings.

### Linux example

Use `browse --version` and check the paired id and display name locally.
Replace both synthetic values in `~/.config/sky-cua/sky-cua.toml`. Set
`browse_binary` to an absolute path if `browse` is outside the service PATH.
For JS, set `codex_socket_path` to an absolute path under a private
directory if overriding the default. Use that same path for the caller.

```toml
[browser_control]
browse_id = "example-team"
browse_name = "Example Chromium"
```

## Linux capability changes

`browser_rank`, `browser_eval` and `browser_move_mouse` are unavailable,
including with previous opt-ins. Browse lacks the observed visibility,
positive bounds and stable generation/ref evidence required for ranking.
Use a fresh AppShot for input. Scroll the viewport without coordinates.
Callers must use the live command list. Arbitrary CDP and filesystem or
clipboard access are unavailable through Browse.

## Consumer and distribution inventory

| Surface | Retained purpose |
| --- | --- |
| Direct MCP, OpenCode, Pi and OpenClaw | One installed `sky-cua-client` on PATH, shared service protocol, scheduler, lease and tab ownership. `LegacyUnknown` and `LegacyFallback` classify callers without recognized metadata. They never select a transport. |
| JS, standalone REPL and Codex caller socket | The `extension` type is the external API category. `extension_tab_id` is a caller wire field. `opencode_browse` and provider `browse` identify the service. |
| Browse CLI and its paired extension | User-managed external dependency. Sky ships the client and skill on both platforms. Neither installer registers a browser host. |
| Codex Desktop and ChatGPT app references | The app owns the session-bound `host_provided_iab` endpoint, native Browser plugin and navigation helper integration. The disabled `browser-use@openai-bundled` entry prevents duplicate plugin activation on upgrade. |
| REPL observations and authentication research | Independent black-box comparison, synthetic [transcripts](../../runtime/cua-node/test/fixtures/repl-v1/README.md) and host integration research |
| Browser ranking and desktop helpers | Shared model code, offline experiments, OS input and compositor integrations are independent of browser distribution. |

The supported paths replace the bundled external browser, its registration,
native relay, platform binaries and local snapshot consumers. Release checks
verify the payload, marketplace, generated guidance and installed launchers.
Negative tests mention retired paths solely to catch regressions. Generic
`chrome-extension://` examples test desktop text input or open the disposable
Browse pairing page. The REPL's explicit diagnostic runtime override is
independent of browser selection.
