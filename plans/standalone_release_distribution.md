# Standalone consumer acceptance

See the [producer runbook](../docs/operations/plugin-release.md).
The original Codex Desktop rebuild target is retired. See
[native plugin ownership](../docs/runtime/compat-plugin-contract.md).

Historical results for the retired OpenClaw integration included 28 passing
focused tests. The unavailable Crabbox/Testbox backend blocked the remote
convergence build. Replacement across both original consumers was unverified.

## Validation and Acceptance

The work is complete only when all of these are true:

- Build: a clean checkout runs `python3 install.py build` without manual component
  preparation and produces one complete target archive.
- Install: checkout and extracted-archive `python3 install.py install` both deploy
  the same fixed layout, plugins, skills, launchers, and detected host
  integration without a hash argument.
- Shape: `~/.local/share/sky-cua` contains no `current`, `releases`, retained
  generation, activation receipt, or rollback state.
- Desktop: active Codex Desktop source and installed resources contain no sky-cua
  pin or Browser trust hash and do not bundle a private release copy.
- Replacement: artifact B overwrites artifact A; after ordinary process restarts,
  Codex Desktop uses B without source changes.
- Live: Computer Use and OpenCode Browse succeed in Codex Desktop and
  Browser Use reports `opencode_browse` with the selected profile.
