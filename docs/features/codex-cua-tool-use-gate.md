# Codex CUA tool-use gate and performance judge

## Status

Shipped (code + harness). Last verified: local Python gate (ruff/basedpyright/
pytest) on the consolidation change set; live VM run is the standing acceptance
gate (KDE Wayland `testing-vm`).

## Summary

One `codex exec` run exercises the full sky-cua computer-use **and** browser-use
tool surface against live fixtures, a deterministic gate proves from the
transcript that the right tools were called with no errors, and a host-side
configured `performance_judge` profile scores the agent's tool-use quality and emits an actionable triage
list. This replaced four redundant agent dialog-dismiss runs and the scattered
single-purpose codex smokes.

## Contract surface

- Profile `codex-cua` in `scripts/run_gui_testing_vm_smoke.py` (dispatch
  `codex-cua-judge`). `--profile codex-cua` runs the VM smoke and the host judge;
  `--profile all` runs only the deterministic VM gate (no host auth in the VM).
- Deterministic gate result: `coverage-summary.json` next to the codex transcript
  (`tools_seen`, `operations_seen`, `surfaces_seen`, `missing_*`, `errors`,
  `ground_truth`, `ok`). Stable pointer at
  `artifacts/codex-e2e/codex-cua/latest.json`.
- Judge verdict schema: `scripts/schemas/agent_perf_judge_verdict.json`
  (`score` 0-100, `subscores` four 0-25 dimensions, `pass`, `summary`, `triage`).
  CLI always writes `judge-verdict.json` and `judge-triage.json`.
- Smoke result schema: `scripts/schemas/cua_full_smoke_result.json`.
- Tunables: `SKY_CUA_JUDGE_THRESHOLD` / `--threshold` (default 70);
  `SKY_CUA_SMOKE_OPENCODE_MODEL` / `SKY_CUA_SMOKE_PI_MODEL` for the wiring-check
  model; `--model` / `--reasoning-effort`
  on the smoke and judge.
- Harness model and reasoning defaults: `scripts/model_profiles.yaml`.

## Behavior

1. Configure [OpenCode Browse](opencode-browse.md) with a disposable paired
   profile in the VM. The `codex-cua` profile starts the GTK pointer fixture
   and a loopback HTML page. The agent checks status and uses its own new
   tab. It never needs a loan to drive a tab it just created.
2. One `codex exec` drives desktop and browser actions through the Computer
   Use plugin. The output records the plugin surface. Browser evidence includes
   an independent form marker, scrolling and a pixels-only canvas token.
3. The deterministic gate (`scripts/_cua_coverage.py`) parses
   `transcript_mcp_tool_calls`, merges started/completed items, and fails on any
   missing required tool/operation/surface, any tool error, or any fixture
   ground-truth mismatch. It always writes `coverage-summary.json`.
4. The runner pulls the transcript + summary + last-message to the host and runs
   `scripts/live_agent_perf_judge.py`. The judge condenses the transcript
   (image/result payloads stripped, head/tail elision, char budget), runs in an
   isolated tool-free Codex home with host auth, scores against the rubric
   with the coverage matrix as ground truth, hard-fails below the threshold, and
   always emits triage. It runs even when the deterministic gate failed.
5. Overall success = deterministic gate passed AND judge passed.

## Source paths

- `scripts/live_codex_cua_smoke.py` — the single-run smoke + deterministic gate orchestration.
- `scripts/_cua_coverage.py` — required tool/operation/surface sets + coverage/no-error analysis.
- `scripts/_agent_perf_judge.py`, `scripts/live_agent_perf_judge.py` — host judge.
- `scripts/schemas/cua_full_smoke_result.json`, `scripts/schemas/agent_perf_judge_verdict.json`.
- `scripts/testing-vm/profiles/codex-cua.sh`, `run-profile.sh`, `all.sh` — VM dispatch.
- `scripts/run_gui_testing_vm_smoke.py` — `codex-cua` descriptor + `run_codex_cua_judge_profile`.
- `scripts/gtk_pointer_smoke_fixture.py` — fixture (check button + combo box added).
- `scripts/live_agent_mcp_smoke.py` — `--mode wiring` for the opencode/pi checks.

## Verification

- Host (no VM): `uv run ruff format --check scripts && uv run ruff check scripts &&
  uv run basedpyright && uv run pytest`. Unit tests cover `_cua_coverage`
  (coverage/no-error/merge) and `_agent_perf_judge` (condenser + threshold) in
  `scripts/test_live_smoke_helpers.py`.
- Live (VM, KDE Wayland): re-sync host codex auth first (see the
  `testing-vm-codex-auth` memory), then `--profile codex-cua --sync-codex-settings`.
  Confirm the Browse profile is connected, `coverage-summary.json.ok` is
  true, and `judge-verdict.json` scores >= threshold.

## Known limitations

- The VM needs a configured Browse pairing and live browser.
- Exact operation/tool spellings and model-profile defaults
  are validated on the first live VM run; the required set is tuned honestly if a
  fixture cannot prove a tool.
- The judge is an LLM and is non-deterministic near the threshold; it is layered
  on top of the deterministic gate, not a replacement for it.

## Related

- `docs/operations/gui-desktop-test-harness.md` — operator runbook.
- ROADMAP "Diagnostics and operator UX".
