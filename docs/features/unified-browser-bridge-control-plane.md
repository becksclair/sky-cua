# Browser control plane

The Sky service owns scheduling and tab isolation for [Browse](opencode-browse.md).
Direct MCP and JavaScript callers enter the same runtime through separate
[protocol endpoints](../runtime/browser-control-plane-protocol.md). The in-app
browser has its own task-bound endpoint outside this runtime.

The service scopes access by caller and group, serializes conflicting work,
and retains ownership across calls. A new task tab belongs to its creator.
Lending makes a user tab eligible for an explicit claim. Returning it,
revocation and browser disconnect are distinct events. Changing the selected
profile requires a restart and a fresh status check.

Run `just verify-rust` for scheduler, ownership and adapter tests. With local
debug binaries built, `scripts/test_browser_control_acceptance.py` checks
both entry points and restart against a deterministic Browse peer. See
[disposable acceptance](opencode-browse.md#disposable-acceptance) for the
separate live path and [migration](../operations/browser-control-plane-migration.md)
for upgrading an existing deployment.
