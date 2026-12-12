# Optional browser target ranking

The ranking models and validation code remain available to offline tests and
research. Browse does not expose `browser_rank`. Its projection lacks verified
positive bounds, observed visibility and stable generation/ref evidence.
The former opt-in cannot enable it. IAB does not use this ranker.

## Model design


The client obtains structured browser semantics without sending screenshots to
models. Only enabled controls with finite positive bounds and observed CSS
visibility are candidates. Transparent native input hit areas remain eligible
because applications commonly draw their visible checkbox UI separately.
Model inputs contain labels, literal roles/tags, bounds, link destinations as
candidate context, the observed page text once in `state.page_text`, and
temporary choice IDs; they exclude executable refs and snapshot tokens. Sending
page text once keeps payloads bounded on candidate-heavy pages; see
[shared page text](../research/2026-11-jev-shared-page-text.md).

A unique explicit exact match skips both providers. Empty candidate sets return
unresolved without a provider request. Otherwise Jev 1.13 is accepted only for
a known non-abstain choice with finite probability in `[0.8, 1]`. Abstention,
low/invalid probability, unknown choices, malformed replies, and transport or
credential errors fall through to Terra (`gpt-6.1-terra`, medium). Terra failure
or abstention returns unresolved. No automatic model-generated selector or
coordinate fallback is used.

After selecting a candidate the client observes again. It must find the same
document generation, opaque ref, name and role in a usable state; otherwise it returns
`target_changed` without a ref. It does not rebind a changed target by label.

### Provider configuration

Jev uses `OPENCODE_API_KEY`, then `OPENCODE_ZEN_API_KEY`, then the existing
`opencode` API-key entry in `$XDG_DATA_HOME/opencode/auth.json` (default
`~/.local/share/opencode/auth.json`). The store is read only when no environment
key is supplied; other providers and credential types are ignored. A failed
request does not retry with another credential. It uses the existing OpenCode
System One endpoint. Enabling this feature authorizes sending
the supplied intent and browser text/candidate metadata to these model routes.
Keep credentials in the environment or provider store, not source or command-line values.

Terra uses `codex` on PATH and the existing login under `CODEX_HOME` (otherwise
`~/.codex`). A cached `gpt-6.1-terra` entry in `models_cache.json` is required.
The adapter creates an isolated temporary home with copied auth and a restricted
model catalog. Shell, editing, browsing, apps, plugins, skills, collaboration and
other tools are disabled; the outgoing tool-free request configuration was
verified against the installed CLI. The catalog preserves model behavior except
tool exposure. Temporary credentials and outputs are removed after the request.

The Jev request has a 30-second total HTTP budget. The Terra subprocess is
bounded to 60 seconds, with bounded output and kill/reap cleanup. Hosts invoking
the tool should allow the combined provider and observation budgets. Unsupported
Codex configuration, missing cache/login, or provider errors return unresolved
rather than switching accounts or providers silently.

### Reusable Rust client

`sky-cua-model-client` is provider-neutral: `ModelClient::post_json` accepts an
endpoint, headers and arbitrary JSON and returns JSON plus elapsed time. It
reuses HTTP connections, bounds responses and timeouts, and exposes safe errors
without URLs, bodies or credentials. Provider payload/response formats remain
in the thin caller adapters. See the crate README for a direct-call example.

## Source paths

- `crates/sky-cua-model-client/`: generic JSON transport and offline tests.
- `crates/sky-cua-client/src/browser_rank_models.rs`: Jev adapter and shared pool.
- `crates/sky-cua-client/src/browser_rank_models/terra.rs`: tool-free Terra adapter.
- `crates/sky-cua-client/src/mcp_tools/browser_ranking.rs`: routing and live ref validation.
- `crates/sky-cua-client/src/mcp_tools/definitions/`: opt-in registry and schemas.

## Related

- [Browser MCP tools](browser-mcp-tools.md)
- [Real browser workflow results](../research/2026-11-jev-real-browser-workflow.md)
- [Model transport](../../crates/sky-cua-model-client/README.md)
