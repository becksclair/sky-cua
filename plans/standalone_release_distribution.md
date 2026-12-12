# Standalone consumer acceptance

See the [producer runbook](../docs/operations/plugin-release.md).
The original Codex Desktop rebuild target is retired. See
[native plugin ownership](../docs/runtime/compat-plugin-contract.md).
OpenClaw passed 28 focused tests. Its remote convergence build was blocked
by the unavailable Crabbox/Testbox backend. Replacement across both live
consumers remains unverified.

## Validation and Acceptance

The work is complete only when all of these are true:

- Build: a clean checkout runs `python3 install.py build` without manual component
  preparation and produces one complete target archive.
- Install: checkout and extracted-archive `python3 install.py install` both deploy
  the same fixed layout, plugins, skills, launchers, native host, and detected host
  integration without a hash argument.
- Shape: `~/.local/share/sky-cua` contains no `current`, `releases`, retained
  generation, activation receipt, or rollback state.
- Desktop: active Codex Desktop source and installed resources contain no sky-cua
  pin or Browser trust hash and do not bundle a private release copy.
- OpenClaw: a fresh agent home receives both exact plugin identities through
  native install before its first thread; OpenClaw does not read or hash installed
  plugin bytes.
- Replacement: artifact B overwrites artifact A; after ordinary process restarts,
  both consumers use B without source changes.
- Live: Computer Use and external-extension Browser Use succeed in both consumers;
  OpenClaw uses the requested Codex model with no fallback, and Browser Use reports
  `extension_native_host` and `isIab=false`.
