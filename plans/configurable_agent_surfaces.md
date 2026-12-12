# Installed surface acceptance

[Source and stdio verification](../docs/features/mcp-tool-surface.md) cover
the projection matrix. Installed acceptance remains open.

Verify one all-enabled regression install, one browser-only install, and one mixed `desktop+phone` install. For the mixed and browser-only installs, inspect the real host's `tools/list` and installed/enabled skills, then execute at least one live action on every enabled surface and confirm no disabled surface is discoverable. A Saga/Hermes deployment is a suitable proof for the provisioning path once its desired surface subset is chosen; Asgard/Codex is the proof for managed plugin-skill disabling.
