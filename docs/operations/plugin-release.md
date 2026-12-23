# Plugin deploy and standalone release runbook

Use this runbook for Codex plugin lifecycle work. There are two producer lanes
and one release pipeline; there is no marketplace publish step:

- `python3 scripts/deploy_plugin.py` — legacy fast deploy for older packaged
  consumer resources; current native ChatGPT installations use the fixed-root
  install command below.
- `python3 install.py build` and `python3 install.py install` — standalone
  distribution and fixed-root machine install.
- `python3 install.py release` — guarded standalone version commit and tag push.
- `scripts/release_pipeline.py validate|smoke-install` — check a built archive's
  safety and identity, then install it into an isolated temporary home.
- `scripts/verify_darwin_release.py` — compare an Apple Silicon archive with
  the producer revision, guest receipts and an optional installed tree.
- `scripts/macos_pipeline.py` — test each commit on `main` in the background and
  release a tested one for Apple Silicon.

## Core invariant

Keep exactly one active `computer-use` MCP server. Local development retains
the compat-first `computer-use@openai-bundled` projection with
`sky-cua@local` as its disabled payload carrier. Linux standalone distribution ships
native `computer-use@openai-bundled` and `browser@openai-bundled` plugins and
enables the selected surfaces in detected hosts. The
Browser plugin source is the fixed-root
`codex/openai-bundled/plugins/browser/` directory; do not add or project a
`browser-use` plugin alias. When the native ChatGPT Browser is present, its
unchanged package takes precedence over that fallback source.

Keep one enabled copy of each bundled sky-cua skill. The standalone installer
projects `computer-use`, `browser-use`, and `phone-use` from the fixed installed
payload rather than from a versioned generation. ChatGPT loads the three skills
from the installed `computer-use` plugin; duplicate shared skill entries are
disabled. The installer uses the native Codex `plugin/install` API to refresh the
cache, including same-version skill changes. Other hosts receive relative links
to the fixed payload; old installer-owned copied skills and generation routers
are migrated without replacing unowned skills.

With native Browser enabled, Codex also receives the focused
`sky-browser-enhancements` skill under its own skill root. It loads the helper
from the fixed install tree and decorates an existing native tab explicitly.
It does not replace native Browser instructions, fork the reserved plugin
version, or rewrite the app's trusted-service mappings. Native startup
reconciliation can therefore retain its packaged baseline.

## Local iteration

When changing runtime code, scripts, guidance, skills, or plugin metadata, use:

```bash
python3 install.py install
```

This incrementally refreshes the durable build outputs and installs the fixed
tree, host configuration and skills. The native `plugin/install` API owns
Browser cache materialization. Native Browser keeps its original identity;
Sky's helper and supplemental skill remain outside the app-owned cache.

The development fallback includes its own assembled runtime when the native
Browser is absent. Its cache identity covers that runtime and the generated
adapter/configuration. Standalone production selects
`--browser-runtime-mode standalone` internally, and carries one runtime at the
fixed root.

Codex registration stages its source under
`CODEX_HOME/.tmp/bundled-marketplaces/openai-bundled` before `plugin/install`.
The official 0.149 client and the current native client both accept this layout;
there is no version gate or silent filesystem fallback. A registration failure
reports its phase and completed/unfinished plugins while preserving the error.

## Build the standalone artifact

From the repository root:

```bash
python3 install.py build
```

Build on the target host with the [verified seed](cua-node-dependency-bumps.md#provision-or-replace-the-seed).
The Linux builder refreshes these outputs in its checkout:

```text
dist/plugin/sky-cua
out/components/cua-node-linux-x64-glibc
dist/standalone/sky-cua-linux-x64-glibc
dist/sky-cua-linux-x64-glibc.tar.gz
```

Do not redirect normal builds into a temporary directory. The stable checkout
paths preserve precompiled artifacts and make repeat builds incremental. The
standalone tree includes the Sky browser client. Pair Browse separately.

On Apple Silicon substitute `darwin-arm64` for `linux-x64-glibc`. Both archives
carry the full Node runtime and Browser package. The Mac desktop archive omits
the Codex marketplace, Linux helpers, phone companion and generated model docs.
The separate native artifact staging scripts also know other platform names.
They do not produce standalone archives for those platforms.

Release builds pin the repository's `[profile.release]` settings (`opt-level = 3`,
`lto = "thin"`, `codegen-units = 16`, `panic = "unwind"`, `debug = 1`,
`strip = "none"`) through `.cargo/config.toml` and `build_plugin.py --config`
overrides. Apple Silicon release builds also set
`RUSTFLAGS=-Ctarget-cpu=apple-m1`, so a developer's `~/.cargo/config.toml` or
`CARGO_PROFILE_RELEASE_*` environment cannot turn shipped binaries into
`panic = "abort"`, stripped, or build-Mac-tuned artifacts.

Inspect the Linux archive directly:

```bash
tar tzf dist/sky-cua-linux-x64-glibc.tar.gz
```

It must expand under `sky-cua-linux-x64-glibc/` and include `RELEASE.json`,
`install.py`, `bin/`, `browser/`, `codex/`, `skills/`, and `docs/`. It must not
contain release generations, a `current` selector, activation receipts, or a
rollback controller.

## Install on a clean machine

Copy and extract the archive, then run the one install command:

```bash
tar xzf sky-cua-linux-x64-glibc.tar.gz
cd sky-cua-linux-x64-glibc
python3 install.py install
```

The destination is fixed:

```text
${XDG_DATA_HOME:-~/.local/share}/sky-cua
```

There is no generation id, manifest hash, rollback command, or selectable
install-root argument. Installation replaces the root, projects stable
launchers, links packaged skills, and configures
detected host integration. ChatGPT gets the bundled plugins, Claude Code and
existing Claude Desktop configuration get `sky-cua` and `node_repl`, and OpenCode
gets native `mcp.servers` entries. Existing host settings and permissions are
preserved. Before it changes the Codex or OpenCode config, the installer saves
the previous file in `.sky-cua-backups` next to it. OpenCode uses
phase-specific startup/catalog/execution timeouts;
its tool catalog becomes available asynchronously after startup. Repeating the
command converges to the
same layout and removes stale files from the previous payload.

Existing host processes may retain their MCP catalog. Validate in a fresh host
session after installation. Claude Desktop Chat can cache its configuration; on
builds that expose it, `Developer > Reload MCP Configuration` forces a reread.
If that menu is unavailable, its next normal app restart is the reload boundary.
The embedded Claude Code engine reads user-scope MCP settings independently.

Every state-changing desktop/browser call must carry the current observation's
`appshot_id`; a `snapshot_id` alone is insufficient. An action rejection with a
recovery AppShot requires inspecting that state before retrying. Browser open or
navigation can itself return the AppShot for the next action.

## Producer-safe validation

Use a disposable checkout and home. After `python3 install.py build`, set
`target` to the platform built above and run from the checkout root with
Python 3.14. Keep real consumer CLIs and settings out of the installation.

```bash
work="$(mktemp -d)"
work="$(cd "$work" && pwd -P)"
python="$(command -v python3.14)"
tar -xzf "dist/sky-cua-$target.tar.gz" -C "$work"
(
  cd "$work/sky-cua-$target" &&
  env -i HOME="$work/home" XDG_DATA_HOME="$work/home/data" PATH=/usr/bin:/bin \
    "$python" -B install.py install
)
export SKY_CUA_RELEASE_ROOT="$work/home/data/sky-cua"
(
  cd runtime/cua-node &&
  bun run acceptance:installed-transcript -- --runtime-root="$SKY_CUA_RELEASE_ROOT" --json &&
  bun test production/repl-subsystem-acceptance.test.ts test/runtime-workbench.test.ts \
    test/fixtures/repl-v1/transcript.test.ts
)
```

Run the Linux x64 checks offline with local Chromium and the checkout's
`out/components/cua-node-linux-x64-glibc`. With multiple browsers installed,
prefix the command with `CUA_NODE_CHROMIUM_EXECUTABLE=/usr/bin/chromium`
or set that variable to your chosen browser's absolute path.

```bash
bun test packages/browser-use/test/fallback-runtime.integration.test.ts \
  runtime/cua-node/production/full-subsystem-acceptance.test.ts
```

`SKY_CUA_RELEASE_ROOT` selects test input only. A missing explicit installation
or failed media row fails the run. Without the variable the fallback test
can synthesize release metadata, so a pass cannot certify an install. Its
socket peer is a fixture. The subsystem test uses real headless Chromium
for local input and readback. Neither establishes connected Browser behavior.

Check that every launcher and `RELEASE.json` path resolves under the install
root. Add a marker at the root and a stale file under `bin/`, then reinstall.
Linux replaces the whole tree and removes both. Darwin removes the stale
binary but preserves the root marker and unrelated skills. Launcher targets
must stay stable on both platforms. Run `unset SKY_CUA_RELEASE_ROOT` before
removing the disposable home so later tests do not target the deleted install.

### Verify an Apple Silicon release

Run this producer check on macOS from a trusted checkout with the expected
commit and tag available locally. Use a stable `standalone-vX.Y.Z` tag or a
full lowercase commit SHA. A tag must resolve to a commit whose
`PRODUCT_VERSION` matches it. The installer itself does not need Git.

```bash
set -e
archive=dist/sky-cua-darwin-arm64.tar.gz
expected=standalone-v0.12.11  # substitute the release under test
work="$(mktemp -d)"
work="$(cd "$work" && pwd -P)"
python="$(command -v python3.14)"
verify_darwin_release() {
  "$python" -B scripts/verify_darwin_release.py \
    --archive "$archive" --expected "$expected" "$@"
}
verify_darwin_release > "$work/archive.json"
```

Stop on a nonzero exit. The JSON report gives the first mismatch, the
resolved revision and archive SHA-256, with file counts as they become
available. The verifier reads Git blobs without checking out or running the
archive's Python code. It compares tracked sources, both Darwin locks,
installer files, launchers, app instructions and shipped skills with Git.
Generated source inventory entries are checked against the locked runtime.
Generated licenses and the SBOM are checked against the Node manifest and
the installed copies, with no independent Git pin.

The desktop checks include the arm64 binaries and the service app's identity
and signature. Both Apple-anchored persistent signatures (Developer ID
Application and Apple Development, using
`com.heliasar.sky-cua.service` with a non-`cdhash` designated
requirement) and the ad hoc `.local` identity are valid; ad hoc builds
cannot claim the persistent identifier, and in-place upgrades refuse to
replace a signed installation with a different signing identity or ad hoc
build unless `SKY_CUA_ALLOW_SIGNING_IDENTITY_CHANGE=1` is set. Darwin
producers mark builds with dirty Rust or Node inputs ineligible for release.
Local builds remain usable. The native binaries carry no producer revision.
Their link to Git relies on the producer's clean-tree check, which older
builds applied only to Node inputs. Verification does not rebuild the native
binaries.

Use the **same archive** in the guest and for installation. Set `guest` to
the guest's `evidence/archive.json`. Repeat `--receipt` for additional runs.
Each must match the archive's `sha256`, `producer_commit` and
`release_eligible`. Keep reports outside the package. For an upgrade, seed
the disposable home with a previously verified installation at the same
data root before the loop. With an empty home this tests a clean install
and reinstall.

```bash
verify_darwin_release --receipt "$guest" --receipt "$work/archive.json"
tar -xzf "$archive" -C "$work"
for pass in first reinstall; do
  (
    cd "$work/sky-cua-darwin-arm64"
    env -i HOME="$work/home" XDG_DATA_HOME="$work/home/data" PATH=/usr/bin:/bin \
      "$python" -B install.py install
  )
  verify_darwin_release --installed-root "$work/home/.local/share/sky-cua" \
    --receipt "$guest" --receipt "$work/archive.json" > "$work/$pass.json"
done
```

The public root may link to the XDG installation. The check compares every
shipped file with the archive, including executable access, and rejects
links and extra files within package-owned directories. The one exception
is a regular, non-executable `.DS_Store` created by Finder after installation.
The archive itself has no such exception. Use `-B` to keep
Python bytecode out of the copied installer. Other skills and unrelated
top-level user files are outside the comparison. A matching receipt binds
the archive identity only. Check the guest suite's result separately.

### Reuse proven candidate results

For each standalone release, build the final combined candidate from the
merged `main` commit that will be the parent of the release commit. A PR
head can have the same tree and a different producer revision after squash.
Run the full suite on this candidate. Keep the exact archive, source
revision, build and verification reports, individual suite results and
raw evidence outside the checkout.
After publication, compare that candidate with the actual package from the
published tag. Reuse passing behavioral results only where you can establish
equivalence. Results from another release or an earlier feature branch do
not qualify.

For repeatable builds, keep the toolchain, signing settings and absolute
build paths stable. Use a clean staging directory at the same path for each
build and retain its outputs separately. A different linker UUID changes the
signed bytes. Never strip or replace it to make the comparison pass.

A certificate signature also contains the time it was made. The producer
therefore signs each service app once and keeps it in `target/signed`. A
release built in the candidate's checkout gets the signature that was tested,
as long as the unsigned app and the certificate are the same.

**Always run fresh on the release.** Keep all required release gates. Verify
the published tag, package provenance, checksums and signatures. Test clean
installation, upgrade from the previous release, rollback and restoration.
Check permissions, client and service integration, and live smoke behavior
using the tagged package. Observe the intended effect in the target. An
acknowledgment alone cannot prove it.

On Apple Silicon, run the archive and guest checks above on the release.
Set `candidate` to the retained candidate archive and `candidate_guest` to
the corresponding guest's `evidence/archive.json`. Repeat
`--candidate-receipt` for additional candidate receipts. Keep `--receipt`
for the exact tagged bytes.

```bash
verify_darwin_release --receipt "$guest" \
  --candidate-archive "$candidate" --candidate-receipt "$candidate_guest" \
  > "$work/comparison.json"
```

Require exit zero and a `candidate_comparison` in the report. The verifier
checks both archives independently, pins the candidate to the sole parent
of the annotated tag's commit and permits only the version bump in Git.
It compares all member paths and modes and hashes each payload file,
including the signed binaries, packaged JavaScript, runtime, configuration
and resources. The only permitted byte changes are the product version,
producer revision and the checksums that depend on them. The report lists
the shared hash for each matching file and both hashes for each changed
file. Archive compression and timestamps may differ. Tests that depend on
any changed field must run again.

**Decide per suite.** A package match proves only the package inputs.
For each result, record the suite, run ID, outcome, archive digest, evidence
path and digest, and whether it is **fresh** or **reused**. For reuse, link
the comparison and original passing run. Confirm the harness and fixtures
came from the pinned clean tree. Compare hashes of generated or external
inputs, including staged scripts, fixtures and configuration. Check the
effective arguments, environment and test conditions on both sides, including
OS build, architecture, guest image, app versions, display geometry, grants
and relevant load for timings. A changed harness, missing record or uncertain
behavior requires a fresh run of the affected coverage. If you cannot
establish package identity or bound the affected set, run the full relevant
suite again. This applies to every platform, including those without a
comparison tool. A failed release verification blocks installation.

### Compare components between archives

The candidate comparison above accepts a version-only child of the candidate.
For any other pair of archives, compare their components. The report of every
verified archive holds one SHA-256 per component, plus the Git identities of
the QA harness and of the Rust sources that some suites compile.

```bash
verify_darwin_release --compare-components "$earlier/archive.json" > "$work/archive.json"
```

| Component | Contents |
| --- | --- |
| `rust_service`, `rust_client`, `rust_overlay_host` | Native binaries, the service app and their launchers |
| `cua_node` | Node, `node_repl`, native addons, locks and licenses |
| `browser_client`, `sky_cua_js` | First-party JavaScript |
| `skills` | Shipped skills |
| `installer` | `install.py`, its scripts and packaged resources |

`component_comparison` lists `reusable_suites` and gives the reasons for each
entry in `required_suites`. The rules fail closed:

- A changed component reruns every suite that uses it.
- A changed harness file reruns the suites that own it. A shared, added or
  removed file reruns every suite.
- Changed Rust sources rerun the suites that compile probes or daemons.
- A file that belongs to no component reruns every suite. So does a report
  without digests.
- `packaging`, `upgrade` and `upgrade-denied` run on every new archive. They
  bind its identity, installation and receipts.

The product version line and the first-party hashes in `runtime-lock.json` do
not count as component changes. The comparison says nothing about arguments,
external applications or the guest. `run_wave.py` checks those too.

When you add a suite or a harness file, update `SUITES` and `HARNESS_OWNERS`
in `scripts/verify_darwin_release.py`. Tests compare both with the smoke
runner's imports and with what `build.sh` stages.

### Run the macOS QA wave

`scripts/macos_qa/run_wave.py` runs the suites for one archive and writes the
record that the next wave can reuse. Print the plan first. It needs no guest
and lists missing inputs.

```bash
python3 scripts/macos_qa/run_wave.py --dry-run --json \
  --archive "$archive" --expected "$expected" --reuse-from "$earlier/wave.json"
```

Then repeat the command without `--dry-run`. The wave has three phases:

1. **Shared guests.** Most suites use up to two guests, each leased by its own
   worktree. `--max-functional-guests 1` uses one. The second worktree is
   temporary unless `--lane` names one.
2. **Time limits.** `sequence`, `fast-actions` and `native-timing` fail when
   something takes too long, so no other suite of the wave runs beside them.
   Other work on the Mac can only make a limit harder to meet, so a pass
   stands and the wave does not wait for an idle host.
3. **Second try.** Every suite that failed runs once more on a new guest.
   `wave.json` keeps the first result under `retried`. Read it: a suite that
   needs a second try has a bug, in the suite or in the product.

`--benchmark` also measures `sequence`, `checked-effects`, `effects`,
`fast-actions`, `operator`, `appshot-fence`, `preview-regions` and
`native-timing` one at a time, each in a new guest. It waits for a host without
other virtual machines and with a load below 75% of its cores, and rejects a
result if another one ran beside it. Publish latency only from such a wave. A
default wave proves pass or fail, and its timings are not comparable.

Start from a clean commit and leave both worktrees alone until the wave ends.
The wave runs its own copy of the archive. It rejects a result if the worktree
or an external input changed during the run. Ctrl-C, SIGTERM and SIGHUP stop the
suites, then release the guests and remove the temporary worktree.

The wave leaves out `native`, `engines`, `probes` and the other source probes in
`NOT_IN_WAVE`. Some native clicks, slow reads and engine checks exist only there.
Run them with `just verify-macos-smokes` when a change affects them.

It also leaves out `exclusion`, which only measures captures in the guest. Its
verdict needs a recording of the guest's display from the host, and Sky Box does
not serve that display. When the component comparison requires `exclusion`, run
`python3.14 scripts/macos_qa/record_exclusion.py "$archive" "$output"`. It
starts its own guest and exits zero only for a
[passing verdict](../features/agent-cursor-overlay.md#macos-panel-host).
It also leaves out `operator-soak`, an opt-in standalone soak harness documented
below. The plan and `wave.json` list every suite that the wave leaves out as
`not_in_wave`.

| Invocation | Use | Suites run | `sequence`, `checked-effects`, and `appshot-fence` |
| --- | --- | --- | --- |
| Default (`run_wave.py`) | Pull requests, candidates, and release waves | Every suite in `WAVE` (including `native-timing` and `preview-regions`) | 5 warm repetitions + every fault case |
| `--benchmark` | Published latency tails and statistical benchmarks | Every suite in `WAVE` | 100 warm repetitions + every fault case |

There is no deferred-suite mode: the default wave runs every suite and every
fault case. Pass `--benchmark` only when you
need 100-repetition statistical tails for `sequence`, `checked-effects`, and
`appshot-fence`. A passing `--benchmark` (100-rep) result satisfies a default
(5-rep) wave on reuse, whereas a 5-rep result reruns when `--benchmark` is
requested, as does every timed suite that a default wave ran. The total time depends on what can be reused, which
`estimated_guest_seconds` in the plan shows before you start.

**Inputs.** Set these to the same files that earlier runs used. The runner
passes each suite only the ones it declares.

| Variable | Suites |
| --- | --- |
| `MACOS_QA_CHROMIUM_APP` (Brave), `MACOS_QA_ELECTRON_ZIP` | `gestures`, `native-timing`, `cold`, `scroll`, `shortcuts`, `background_web`, `background_pointer` |
| `MACOS_QA_BROWSE_CHROMIUM_APP` (Chrome for Testing), `MACOS_QA_BROWSE_EXTENSION`, `MACOS_QA_BROWSE_BINARY` | `browse` |
| `MACOS_QA_FENCE_BASE` | `appshot-fence` |
| `MACOS_QA_NODE_ONLY`, `MACOS_QA_CODEX_BINARY` | `upgrade-denied`, `upgrade` |

**Permissions.** `cua-screen-only`, `upgrade`, `cua` and `launch` need the app
approved in the guest. `scripts/macos_qa/approve_in_guest.py` writes the entry
that the switch in System Settings writes, bound to the app's code signature.
It refuses to run outside a Sky Box guest. The suites then check with the
service which permissions it has. `--consent-command` names another program
that gets `screen-recording` or `accessibility` as its argument and exits zero
once that is approved. If it fails, those suites end as `needs-consent`. It
runs with the environment of the suite that needs the approval. If another project
parked the guest, `approve_in_guest.py` wakes it with `sky-box up` and waits up
to 30 minutes. The wave stops an approval that takes 10 minutes longer than
`--queue-wait`.

**Reuse.** A result carries over only if the component comparison allows it and
the repetitions, external inputs, guest image and evidence digest match. Timed
suites also need the same Mac model and macOS version. A reused result keeps
its original archive digest, run ID and evidence path. To resume a failed wave,
pass its own `wave.json` with the same archive.

`wave.json` goes to a new folder under `~/.local/state/sky-cua/waves`, or to
`--output`. It records each suite as `passed`, `failed`, `reused`,
`blocked`, `needs-consent` or `not-selected`, with the reason.

| Exit | Meaning |
| --- | --- |
| 0 | Every suite passed or was reused |
| 1 | A suite failed, a guest could not be released or the archive changed |
| 2 | Refused before any guest started |
| 3 | Incomplete: an approval is missing, a benchmark never got a quiet host or `--only` was used |

#### Opt-in standalone operator soak (`operator-soak`)

`operator-soak` is an opt-in standalone stress and leak-detection harness
against the installed `sky-cua-service`, `sky-cua-client`, and AppKit `Operator`
fixture (#183). It is listed in `NOT_IN_WAVE` in `run_wave.py` and is **never**
part of a release or deploy gate.

```bash
# Default 30-minute (1800s) soak against the staged or built Darwin archive:
just verify-macos-smokes operator-soak

# Shorter smoke soak (minimum 10s), via CLI flag or env var:
just verify-macos-smokes operator-soak --duration-seconds 60
MACOS_QA_SOAK_SECONDS=60 just verify-macos-smokes operator-soak
```

Each soak cycles continuously through verified 4-press sequences, real HID
interruption with stale-basis refusal and bounded `settle_ms` resume, `revise`
+ mid-sequence `cancel` + Escape stop, `read_only` + socket `mac.compact_map.v1`
+ foreign `caller_token` refusal (`SKY_CUA_OPERATOR_FOREIGN`), and periodic
mid-soak `sky-cua-service` restarts, followed by an idle cooldown window. It
writes per-cycle and idle telemetry to `evidence/soak-samples.jsonl` and the
aggregate leak/idle verdict to `evidence/soak-summary.json`.

### Background candidates and Apple Silicon releases

`scripts/macos_pipeline.py` runs the steps above without anyone waiting for
them. A LaunchAgent on the release Mac looks for a new commit on `main` every
two minutes, runs the checks of `install.py release`, builds it and runs the wave,
one commit at a time. If several commits land during a wave, only the newest is
tested next. A wave uses up to
two guests while the Mac is in use. GitHub shows the outcome beside the commit
as `macos-qa`.

```bash
python3.14 scripts/macos_pipeline.py status
python3.14 scripts/macos_pipeline.py release --patch
python3.14 scripts/macos_pipeline.py retry
```

`release` works on the newest commit of `main`. It waits for a running
candidate and publishes nothing unless that candidate passed. Then it:

1. runs `install.py release`, which verifies again, commits the version and
   pushes the tag
2. builds the tag and requires a matching `candidate_comparison`
3. installs, rolls back, restores and reinstalls in a throwaway home, checks
   every installed file and runs the installed transcript
4. runs the wave on the tagged archive, where every suite with unchanged inputs
   reuses the candidate's result
5. installs the release on this Mac, waits until the running service has been
   quiet for longer than any request may take, restarts it and runs `doctor`

If `main` moves before the tag is pushed, the release follows the newest
commit. After a crash the agent asks the remote whether its tag arrived, and
then finishes or undoes the release.

A failed candidate or release stays failed until `retry` or `release` asks for
it again. It then continues from its own last wave. A newer commit also reuses
every suite that passed in a failed wave, if its inputs did not change. If the comparison with the
previous release requires `exclusion`, the candidate runs it too, after its
wave.

**Set up.** Give every input from the table above once. The previous release is
the starting point for the upgrade and rollback checks. Add a release that was
made elsewhere the same way before the next candidate.

```bash
python3.14 scripts/macos_pipeline.py setup \
  --previous standalone-v0.12.22 "$archive" \
  --input MACOS_QA_CHROMIUM_APP="/Applications/Brave Browser.app" \
  --input MACOS_QA_ELECTRON_ZIP="$inputs/electron.zip"
```

Everything is under `~/.local/state/sky-cua/pipeline`: the checkout, each
result with its logs, `pipeline.log` and the settings. Do not work in that
checkout. The agent resets it. Commands run in the LaunchAgent because a shell
from SSH cannot use the signing key. To stop it, run
`launchctl bootout gui/$(id -u)/dev.bex.sky-cua.pipeline`. A running wave then
releases its guests first.

### Consumer contract and local evidence

- Select the target archive and compare its embedded product, target and
  version with the requested `standalone-vX.Y.Z`. The Linux-only
  `scripts/release_pipeline.py validate` and `smoke-install` take `--archive`
  and `--tag`. Neither requires creating a tag. Consumers expecting a
  generation selector or an automatic tag deployment need a separate update.
- Use `paths.node_repl` to discover the installed runtime. On Linux,
  `paths.codex_marketplace` lists `computer-use` and `browser`. The latter's
  adapter imports `@heliasar/browser-use` from the runtime. Check its version
  and exports against `manifest.json`'s `components.browser_use`. The
  `paths.browser_client` copy has identical bytes but cannot replace the
  trusted package. A consumer needs no Browser version or trust hash pin.
- The December 2026 check used fresh Linux x64 and ad hoc signed Apple Silicon
  archives. Both passed target lock verification, isolated reinstall, installed
  transcript, 12 REPL cells and PDF.js. Both plugin copy and symlink installs
  preserved the launcher bytes. An explicit absolute Node override selected
  a second extracted runtime. A relative path, invalid manifest, missing
  runtime and modified producer source each raised a diagnostic. Both plugins
  retained the MCP allowlist, including `SKY_CUA_SERVICE_PATH` and
  `SKY_CUA_OVERLAY_HOST_PATH`.
- The offline Linux build reused a locally built debug companion APK. Its
  package name, version, SHA-256 and signing certificate matched the staged
  sidecar. No device or production signing was involved. The installed
  fallback reached the fixture peer, and all ten subsystem checks passed,
  including typing and reading back text in headless Chromium.
- The three public v1 transcript checks cover discovery and two synthetic
  sequences, replacing the three external upstream-5307 comparisons in #104.
  Consumers must verify their own wrapper patch separately. The launcher
  omits the legacy `CODEX_NODE_REPL_LEGACY_FALLBACK` search and
  `CODEX_BROWSER_USE_NODE_PATH` alias. Use an absolute `NODE_REPL_NODE_PATH` override.

## Cut a release

From a clean `main` checkout synchronized with its configured upstream, run:

```bash
python3 install.py release                 # default: next minor
python3 install.py release --patch
python3 install.py release --minor
python3 install.py release --major
python3 install.py release --version 2.3.4
```

The command accepts stable `X.Y.Z` versions only and requires the explicit
version to increase. It updates only `scripts/standalone_release.py`, runs
`just verify`, creates a scoped version commit and annotated
`standalone-vX.Y.Z` tag, then atomically pushes exactly `main` and that tag. It
requires exactly one configured push destination and does not publish or deploy
locally. Do not use it with unrelated staged, unstaged, or untracked files.

The pushed tag no longer triggers anything. Release publication and the Saga
deployment ran as Gitea workflows, and Gitea is retired. Build and check the
archive locally:

```bash
python3 install.py build
python3 scripts/release_pipeline.py validate --archive dist/sky-cua-linux-x64-glibc.tar.gz --tag standalone-vX.Y.Z
python3 scripts/release_pipeline.py smoke-install --archive dist/sky-cua-linux-x64-glibc.tar.gz --tag standalone-vX.Y.Z
```

Saga's `/opt/homelab/scripts/deploy-sky-cua` hook downloaded a published
release, so automated Saga deployment has no working path until a new
publication target replaces Gitea.

## Local Codex config reset

If local-development `~/.codex/config.toml` state is stale, clean only the
sky-cua plugin/compat entries and preserve unrelated trust, auth, model, and
curated plugin settings. Then rerun:

```bash
python3 scripts/deploy_plugin.py
codex mcp list --json
```

The cheap proof is one `computer-use` server. For an exact tool contract:

```bash
python3 scripts/probe_mcp_tool_surface.py --installed
```

## Verification

For standalone producer changes:

```bash
uv run ruff format --check scripts
uv run ruff check scripts
uv run ty check scripts
uv run pytest scripts/test_standalone_release.py scripts/test_standalone_release_command.py \
  scripts/test_verify_darwin_release.py scripts/test_darwin_release_comparison.py \
  scripts/test_release_pipeline.py scripts/test_macos_wave_runner.py scripts/test_operator_soak.py
python3 install.py build
tar tzf dist/sky-cua-linux-x64-glibc.tar.gz
```

Run broader Python, Rust, and CUA Node suites when the corresponding runtime or
shared contract changed. After verifying the producer artifact, run live Codex Desktop
acceptance in its consumer repository.

## Related

- [`docs/features/release-package.md`](../features/release-package.md)
- [`docs/features/one-shot-installer.md`](../features/one-shot-installer.md)
- [`docs/features/codex-desktop-compat.md`](../features/codex-desktop-compat.md)
