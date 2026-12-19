# Live test model policy

Sky CUA acceptance uses exactly `gpt-6.1-terra`. Codex runs at medium effort.
The [profiles](../../scripts/model_profiles.yaml) supply identifiers to the
[resolver](../../scripts/_model_profiles.py). An explicit selection must agree
with the selected host, its environment and the active test configuration.
An empty string, alias, variant, different provider or conflicting setting
blocks the run. Never retry a blocked route on another model or host.

## Request inventory

The following entry points live under `scripts/`. A shared launcher checks
the actual invocation. Verify every host independently before claiming a pass.

| Entry point | Inference boundary |
| --- | --- |
| `live_codex_exec_session_env_smoke.py` | Codex exec and optional tool visibility request |
| `live_codex_exec_text_readback_smoke.py` | Codex exec |
| `live_app_server_session_env_smoke.py` | Codex thread and turn |
| `live_app_server_text_readback_smoke.py` | Codex thread and turn |
| `live_codex_cua_smoke.py` | Installed Codex actor |
| `live_agent_perf_judge.py` | Separate host Codex exec |
| `live_agent_mcp_smoke.py` | Agent wiring and fixture runs |
| `live_agentic_loop_smoke.py` | Agent fixture or fallback anchor |
| `live_fallback_anchor_smoke.py` | Agent observation of the mpv fixture |
| `live_phone_companion_setup_smoke.py` | Phone setup agent |
| `live_phone_workflow_smoke.py` | Phone workflow agent |

OpenCode and Pi require the exact provider route `openai/gpt-6.1-terra`,
a verified host configuration and fresh model evidence. The ID in the
profile alone grants no permission to send a request. Claude has no approved
route. Preflight must not submit candidate prompts. Keep direct MCP checks and synthetic
compatibility tests free of inference.

## OpenCode and Pi routes

`live_agent_mcp_smoke.py --agent <host> --mode route` checks a route without
inference. Every agent smoke repeats that check before it opens a fixture or
touches a device. A refused route writes the reason to `result.json` or the
phone smoke's `FAIL` line and sends no prompt.

| Host | Offline result | Live result |
| --- | --- | --- |
| OpenCode 2.5.1 | Command, configuration and evidence verified | Not run; live acceptance is out of scope and not tracked |
| Pi 1.7.0 | Command, configuration and evidence verified | Not run; live acceptance stays open in [#167](https://github.com/becksclair/sky-cua/issues/167) |
| Claude Code | Blocked, no approved route | None |

Offline means fake executables in `test_agent_route.py`, plus the real CLIs
against a local mock provider with dummy credentials. Live acceptance needs a
disposable guest. Pi's live acceptance is tracked in
[#167](https://github.com/becksclair/sky-cua/issues/167); OpenCode's remains
unverified and is not tracked.

A route needs all of the following:

- The exact `openai/gpt-6.1-terra` entry in the host's own model list.
- An account login under the `openai` provider. API keys are refused and never
  forwarded, so a run cannot fall back to paid key usage.
- No configuration that overrides the `openai` provider.
- For Pi, `images yes` in the model list. OpenCode's list does not report image
  support, so its route check proves nothing about image input.

The model flag alone does not keep a host on Terra. The runner also closes these
paths:

| Host | Other way to reach a model | How the runner closes it |
| --- | --- | --- |
| OpenCode | A separate small model writes session titles | Title agent disabled |
| OpenCode | User agents, plugins and other providers | Per-run configuration pins built-in agents and denies the rest |
| OpenCode | Code-mode scripts choose their own output | The runner disables code mode for Sky CUA and denies `execute` |
| Pi | User extensions | Only the built-in MCP client loads |
| Pi | Scripts that can call models | sky-cua tools are exposed directly and no others are declared |

After the run, identity comes from every assistant message the host recorded.
Pi reports it in its event stream. OpenCode leaves it out, so the runner reads
the exported session. A missing or different provider or model on any message
fails the run. Each accepted tool call needs a direct host record, a successful
status and a returned result without a declared error. OpenCode script output
cannot prove what a nested call returned. The fallback check reads the
direct observe result in a temporary directory and saves only the verdict.

Pi offers Terra under both `openai` and `openai-codex`. Only `openai` is approved.

## Verify the installed run

1. Use the [Codex CUA gate](codex-cua-tool-use-gate.md) in an authorized
   disposable VM with a previously authenticated installation and paired
   disposable browser. Start with fresh artifact directories. Run the
   actor and independent judge once on the same integrated revision.
2. Check the actor's `model-identity.json` and the separate host
   `judge/judge-run/model-identity.json`. Both require `host=codex`,
   `provider=openai`, `verified=true` and identical requested and effective
   Terra IDs. Check the judge's own `model_identity` in
   `judge/judge-verdict.json` as well. The separate session-env diagnostic
   visibility probe writes its own receipt under `tool-visibility-probe/`.
3. Check the deterministic gate, independent readbacks, image recovery,
   tool evidence and performance score separately. Preserve the Linux
   AT-SPI readback checks for the session and text lanes. A model receipt
   says nothing about changes to a window or device.
4. Share only sanitized revision, installed build, host, model identity
   and outcomes. Keep test homes, session files, prompts, captures,
   transcripts, logs and credentials private.

Codex exec retains the rollout in the isolated test home to join the fresh
`thread.started` ID to its session provider, turn context and matching token
usage. Each invocation must complete one turn and produce its own answer.
Repeated context records for that turn are fine. A failed or second turn,
a missing answer or a reported reroute invalidates the run even when the
CLI exits successfully and usage still names Terra.

The app server reports the resolved model and provider on
`thread/start` before the prompt. The harness disables provider fallback
there, pins `turn/start` and rejects reroute notifications. It accepts a
final answer only from the expected thread and completed turn.

These are **host observations**. They cannot attest to provider-internal weights or a silent
server-side substitution. If independent provider evidence disagrees, block
the result. A prompt echo, request flag or cached catalog never proves usage.

## Diagnose a block

For a conflicting override, inspect the selected host's model variables and
the isolated test configuration. Use a fresh test home without custom
providers or profiles. Leave personal settings unchanged. For absent or
mismatched evidence, confirm that the installed host emits the required
records for this run and that no model reroute occurred. Report unavailable
hosts and missing evidence explicitly. Do not count diagnostic failures as
successful acceptance or change the score threshold to compensate.

Offline checks run with `just verify-python`. The comparison scripts under
`scripts/jev_*` are separate opt-in research. New comparisons label the
Codex judge Terra. Historical Luna measurements remain readable offline.
Freeze new inputs before a new comparison. Production ranking is separate.
