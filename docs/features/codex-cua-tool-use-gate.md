# Codex CUA tool-use gate and performance judge

**Live acceptance was deferred at the user’s request.** It still requires a
fresh installed session on the integrated revision. Offline checks exercise
the MCP client and the gate with synthetic data. They cannot establish that
a live host delivered images to a model or that a user interface changed.

For OpenCode and Pi wiring checks, see the [approved routes](inference-policy.md#opencode-and-pi-routes).

## What counts as a pass

The `codex-cua` profile runs one Codex actor in the disposable KDE Wayland VM
and a separate Codex judge on the Linux host. Both must request
`gpt-6.1-terra` and independently verify that effective model with the OpenAI
provider. The [live test model policy](inference-policy.md) rejects conflicting
overrides. Missing usage evidence or rerouting blocks acceptance. A model
name in a prompt, CLI argument or response is insufficient.

| Check | Evidence |
| --- | --- |
| Installed client | Fresh isolated Codex home, plugin surface, build stamp and SHA-256 of the installed runtime matching the verified host client. No symlink install or forced image support. |
| Tool coverage | All required tools, operations and surfaces in `scripts/_cua_coverage.py`. A later successful retry of the same operation can recover an error. Incomplete calls, unrecovered failures and non-CUA tools fail the gate. |
| Desktop | Inline image plus the GTK fixture's own click, secondary click, drag, scroll, slider (at least 40), drop, toggle, expansion and exact entry state. The actor must also report the exact entry. |
| Browser | New owned tab on the paired profile. The page reports the submitted marker and viewport scroll to the loopback server. The actor must return the expected field and marker. |
| Image delivery | After navigation and scroll on the fixture tab, a successful browser capture must contain a decodable inline PNG, JPEG or WebP with the matching MIME type. A file path alone fails. |
| Visual readback | The captured image must contain this run's bordered canvas and the actor must return the exact case-sensitive random token. The server draws the text into pixels before serving the page. A scaled raster comparison checks the canvas without OCR. The actor home disables the shell and `view_image`. The gate rejects other tools and navigation outside the fixture. |
| Performance | A separate isolated judge evaluates the condensed tool trace, final response and coverage report. Four dimensions score up to 25 each. The joined gate requires at least 70/100 and respects a higher `SKY_CUA_JUDGE_THRESHOLD`. |

The host generates a run ID and checks it against both the guest's
`artifacts/codex-e2e/codex-cua/latest.json` and `coverage-summary.json`.
It verifies the ordered names and SHA-256 digests of the transcript, summary
and final message before judging. An absent, stale or incomplete receipt skips
the judge and fails the run. With valid inputs the judge still runs after a
deterministic failure for triage. Neither result can override the other.
The `all` profile alone cannot satisfy this two-part gate.

## Repeat without new grants on the integrated revision

For a future authorized run, use one coordinator. Start from a clean Linux
checkout with the same architecture as the guest and the development bundle
inputs available. Use a disposable VM with a trusted SSH route, a fresh
desktop service, working input helper and previously authorized capture and
input. Check GTK, Pillow, a real Wayland session and an already paired
[OpenCode Browse](opencode-browse.md) test profile with the browser running.
Both machines need an existing authorized Codex CLI capable of emitting
verifiable model usage. Leave `SKY_CUA_MODEL_SUPPORTS_IMAGES` unset.
Keep `CARGO_TARGET_DIR` consistent across the build, staging and judge steps.
With a custom directory the host copies the selected executables and build
stamp into the guest's `target/release` and compares the installed client's
digest against that same host build.

If any prerequisite is missing, record the blocked route. Do not change
personal settings, grant permissions, sync credentials or substitute another
model. The isolated actor and judge homes contain private auth material and
must stay local. Calling the judged profile directly skips the general VM
runner’s portal setup. It requires existing grants and copies no host settings
to the guest. Use a designated disposable guest checkout because sync
deletes unmatched files there. Set the SSH target, port and known-hosts
file for the existing test VM.

```sh
git rev-parse HEAD
PYTHONPATH=scripts uv run python - <<'PY'
from pathlib import Path
import run_gui_testing_vm_smoke as vm
from build_plugin import stage_bundle

target = ("skycua@127.0.0.1", 22222,
          ["UserKnownHostsFile=artifacts/testing-vm/known_hosts"], Path("/workspace"))
vm.build_host_runtime_artifacts()
vm.verify_host_runtime_artifacts()
stage_bundle(vm.REPO_ROOT / "target/codex-cua-plugin")
vm.sync_checkout(*target)
vm.verify_checkout(*target)
raise SystemExit(vm.run_codex_cua_judge_profile(
    *target, headed=False, wayland_display="wayland-0",
    desktop_env="KDE", sync_codex_settings=False,
))
PY
```

Inspect the newest **matching run ID** under
`artifacts/codex-cua-judge/<timestamp>/`. Read `host-summary.json` for the
gate and judge exit codes, `coverage-summary.json` for the installed build,
actor identity, coverage and ground truth, and `judge/judge-verdict.json` for
the judge identity and score. Keep the triage, raw transcripts, captures,
answer, paths, account details and test homes private.

Share one sanitized receipt across #164, #167 and #168. Record the revision,
installed client digest, platform, plugin surface, actor and judge requested
and effective models, verification flags, automatic inline image delivery,
canvas match, exact readback, observed desktop and browser effects, coverage
failures, both exits, score and threshold. Label missing evidence as blocked.
The VM gate does not establish phone hardware support or the independent
Linux AT-SPI readback in #128.

## Offline checks

Run `just verify-rust` and the following checks from the repository root.
The staged MCP tests use a fake service. The Python fixtures simulate the
actor and judge and cover stale receipts, missing images, wrong pixels,
incorrect identity and the score boundary without live inference.

```sh
uv run pytest -q scripts/test_live_codex_cua_smoke.py scripts/test_live_smoke_helpers.py \
  scripts/test_gui_testing_vm.py scripts/test_model_profiles.py scripts/test_codex_inference.py
```
