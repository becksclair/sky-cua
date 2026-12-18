# macOS Operator Installed Acceptance, Benchmark, and Rollback Report (`standalone-v0.12.20`)

Date: 2026-12-18  
Epic: `#161` · Acceptance issue: `#183`  
Candidate revision: `f311f69de23ae037d303eb1d6f72de3aacf5c9db`  
Tagged release: `standalone-v0.12.20` (`04366f942cd7c155ac666ba22286abd2591a8289`)

## Executive Summary

This report is the combined installed acceptance pass for the `#161` macOS operator architecture on Apple Silicon (`darwin-arm64`), verified against the exact candidate revision (`f311f69d`) and byte-matched tagged release (`standalone-v0.12.20`, `04366f94`).

- **Archive identity & candidate equivalence:** `verify_darwin_release.py --candidate-archive` proved **`3,680 / 3,686` files byte-for-byte identical** between candidate `f311f69d` (`sha256: a22bf4046b683653b46a7188ef9420195a0bde3a11234a54a3a4e4821a03bb1c`) and tagged `standalone-v0.12.20` (`sha256: 2a559581d4eb2a5f9b5ac3dea6c7e50154fc8c94aacae102bb96aa7f2561c6d4`), including all signed binaries (`Sky CUA Service.app`, `sky-cua-client`, `sky-cua-overlay-host`, `node_repl`), packaged JS, skills, and runtime assets. Only the 6 permitted version/provenance metadata files changed (`RELEASE.json`, `licenses/PROVENANCE.json`, `manifest.json`, `sbom.cdx.json`, `scripts/standalone_release.py`, `share/provenance/SKY_CUA_BUILD_ATTESTATION.json`).
- **Release binary profile (`#216`):** Confirmed `__unwind_info`, `__eh_frame`, and `_rust_eh_personality` present on the shipped `Sky CUA Service.app/Contents/MacOS/sky-cua-service` binary built with pinned `panic = "unwind"` and portable baseline Apple Silicon CPU flags.
- **Full `--benchmark` macOS QA wave (`run_wave.py --benchmark` on `f311f69d`):** **39 / 39 non-consent suites passed** (31 non-consent functional suites + 8 timed solo suites including 100 warm repetitions on `sequence`, `checked-effects`, and `appshot-fence` vs `standalone-v0.12.18`; 4 consent-gated suites `cua-screen-only`, `upgrade`, `cua`, `launch` recorded `needs-consent` as expected without `--consent-command`). Unsuccessful earlier passes (`benchmark-wave`, `benchmark-wave-r2`) were preserved separately before resuming into `benchmark-wave-r3`.
- **Sustained 30-minute intense soak (`operator-soak` on `f311f69d`):** Passed (`1,800.4 s`, **`3,189` cycles**, **`6,380 / 6,380` exact presses**, `5` mid-soak daemon restarts / `6` epochs, `0` leaked event taps, `0` held inputs, `0.0` service FD delta across all epochs, `+3.77..+4.14 MiB` bounded service RSS delta, `-1.59..+0.47 MiB` overlay RSS delta, `0.1%` idle CPU during cooldown).
- **Isolated installation, upgrade, rollback & restoration:** Verified clean install, reinstall (preserving top-level user marker and removing stale files under `bin/`), upgrade (`0.12.18 -> 0.12.20`), rollback (`0.12.20 -> 0.12.18`), restore (`0.12.18 -> 0.12.20`), installed transcript acceptance (Node `26.15.0`, all 18 checks), `14/14` REPL subsystem/workbench/transcript tests, and fresh Sky Box guest `packaging` on tagged `0.12.20`.
- **Goal scorecard (native/scripted vs live inference):**
  - **Subsecond stable plan (native/scripted):** **Met on macOS 26.6.2 guest.** Verified 4-control sequence completes end-to-end (`start -> ended`) in **323.08 ms p50 / 381.03 ms p95** (Keypad) and **423.74 ms p50 / 462.47 ms p95** (Reading List) over `n = 100` warm runs; scripted observe-plan-act replay hits **589.92 ms p50 / 794.78 ms p95 (`28/28 < 1000 ms`)** from early read.
  - **Sub-500 ms reaction / interruption (native/scripted):** **Met on macOS 26.6.2 guest.** Single fast checked press via JS: **13.69 ms p50 / 33.00 ms p95** (`n = 101`); first verified effect in sequence (`planned -> first_hit`): **10.08–10.77 ms p50 / 13.70–15.44 ms p95**; operator `send_to_first_effect`: **7.86 ms p50 / 11.69 ms p95**; Escape-to-stop: **8.91 ms**; human activity-to-pause: **0.25 ms**; takeover detect: **84/208 ns** direct, **0.37/0.88 ms** synthetic tap.
  - **Live paid provider inference end-to-end (`#164` / `#168`):** **Unmeasured in this release gate** (no paid model requests were used to satisfy local tests). Independent offline warm-planning and voice-interruption measurements live in [`2026-12-operator-planning-benchmark.md`](2026-12-operator-planning-benchmark.md).

---

## 1. Provenance, Environment, and Package Verification

### Build & Archive Identity

| Artifact | Git Revision | Archive SHA-256 | `release_eligible` | Verification |
| --- | --- | --- | --- | --- |
| Candidate (`0.12.20-rc`) | `f311f69de23ae037d303eb1d6f72de3aacf5c9db` | `a22bf4046b683653b46a7188ef9420195a0bde3a11234a54a3a4e4821a03bb1c` | `true` | `verify_darwin_release.py` exit 0 |
| Tagged `standalone-v0.12.20` | `04366f942cd7c155ac666ba22286abd2591a8289` | `2a559581d4eb2a5f9b5ac3dea6c7e50154fc8c94aacae102bb96aa7f2561c6d4` | `true` | `verify_darwin_release.py --candidate-archive` exit 0 (`3,680` identical files, `6` permitted metadata files) |
| Prior baseline `standalone-v0.12.18` | `6a70424bbc73baabc6d2a9da04edb6a0dec2717c` | `80f2b123fe5914a150d44c15452703aa2caab1c1806768038854d1a5e025c149` | `true` | Used as `MACOS_QA_FENCE_BASE` and isolated upgrade/rollback baseline |

### Test Host & Guest Environment (Guest vs. Physical Separation)

- **Host machine:** Apple Silicon `Mac17,6` running macOS `27.2.1` (host-side isolated install/transcript/verifier runs only; host personal installation was not modified during release verification).
- **Sky Box disposable guest:** Tart arm64 VM image `ghcr.io/cirruslabs/macos-tahoe-base@sha256:65c3133a633fda8753cf1f71f2d55727792d534a2125b0032466563dcc8e58fd`, running **macOS `26.6.2` (Build `25G83`)**, single virtual display `1440×900 @ 1x`.
- **Service peer & TCC grants in guest:**
  - `packaging` (fresh on tagged `0.12.20`, run `438feacf79a14b5aada3a81927fd71fa`): verified installed `Sky CUA Service.app` subject `com.github.becksclair.sky-cua.service.local` across clean install (client PID `880`, socket peer PID `890`) and reinstall (client PID `930`, socket peer PID `929`), `sky-cua-service` binary `sha256: 7625c4f39cd6151fc03c7471a8d459b8749e0bc4d725cdbd5bdd366750cc9034`, Node `26.15.0` ABI 147 (`sharp` Canvas PNG decode).
  - Guest desktop suites ran with inherited Sky Box guest grants (`accessibility`, `post_event`, `screen_capture`) for `sky-cua-service`; `cua-denied` and `upgrade-denied` explicitly verified empty grant sets (`grants: []`) and refusal diagnostics without prompting.
- **Automated unit & contract suites (`just verify` on `04366f94` + PR CI on `f311f69d`):** Rust workspace (`nextest` + `clippy -D warnings` + plain `cargo test` single-process checks across Linux, macOS, Windows), JS (`just verify-js`, `109` tests + `tsc --noEmit`), Python (`just verify-python`, `1,785` tests + `ruff` + `ty`), and `assemble_cua_node.py --check`.

---

## 2. Installed Speed & Tail Latency Matrix (`f311f69d` / `standalone-v0.12.20`)

All timed suites ran solo on a quiet host (`0` concurrent VMs, load `< 75%` of host cores).

### 2.1 Four-Control Stable Sequence (`sequence`, `n = 100` warm runs per route/app, run `9617379542e94ed59feeee20353af71f`)

| App & Route | `n` (warm) | Pass | `planned -> first_hit` (p50 / p95 / p99 ms) | `planned -> last_hit` (p50 / p95 / p99 ms) | `first -> last_hit` span (p50 / p95 / p99 ms) | `planned -> returned` (p50 / p95 / p99 ms) | Full `start -> ended` (p50 / p95 / p99 ms) |
| --- | ---: | --- | --- | --- | --- | --- | --- |
| Keypad · `single` (4 calls) | 100 | 100/100 | 8.26 / 11.49 / 12.80 | 652.44 / 709.38 / 733.21 | 644.65 / 700.22 / 724.12 | 789.01 / 837.01 / 852.14 | 931.40 / 1,001.22 / 1,014.84 |
| Keypad · `point` (4 clicks) | 100 | 100/100 | 184.64 / 239.59 / 245.94 | 796.34 / 901.13 / 935.94 | 605.89 / 698.72 / 725.71 | 795.00 / 899.50 / 932.36 | 974.19 / 1,084.75 / 1,134.72 |
| **Keypad · `sequence` (verified batch)** | **100** | **100/100** | **10.08 / 15.44 / 17.60** | **45.53 / 75.88 / 88.85** | **36.12 / 59.99 / 73.76** | **178.84 / 189.26 / 227.92** | **323.08 / 381.03 / 449.02** |
| Reading List · `single` (4 calls) | 100 | 100/100 | 8.57 / 10.59 / 12.01 | 640.84 / 678.47 / 692.60 | 631.77 / 672.19 / 683.05 | 764.06 / 820.49 / 849.79 | 1,018.32 / 1,084.59 / 1,097.24 |
| Reading List · `point` (4 clicks) | 100 | 100/100 | 178.61 / 232.16 / 236.68 | 771.01 / 873.36 / 899.37 | 590.95 / 674.58 / 708.04 | 769.91 / 871.19 / 897.83 | 1,052.27 / 1,138.29 / 1,211.03 |
| **Reading List · `sequence` (verified batch)** | **100** | **100/100** | **10.77 / 13.70 / 15.87** | **52.21 / 63.29 / 68.91** | **41.39 / 51.01 / 54.29** | **178.29 / 187.38 / 189.71** | **423.74 / 462.47 / 471.69** |

- **Speedup:** `sequence` executes all 4 verified control presses **12.3×–17.5× faster** (`planned -> last_hit`), **4.3×–4.4× faster** (`planned -> returned` including post-action proof), and **2.4×–3.0× faster** end-to-end (`start -> ended`), using `8` AX reads p50 across 4 verified controls.
- **Controlled fault checks:** **28 / 28 passed** across both fixtures (`foreign`, `removed`, `duplicate`, `branch`, `echo`, `replace`, `move`, `unplug`, `cancel`, `disconnect`, `lost-reply`, `late`, `sheet`, etc.) with zero wrong recipients or hidden replays.

### 2.2 Checked Post-Action Effects (`checked-effects`, `n = 101` per group, run `c0456d693ed34b70a4398ed120f2f51c`)

| Caller & Mode | `n` | Pass | Total Latency p50 / p95 / p99 (ms) | AX Reads (p50 / p95) | Speedup vs. `poll` (p50) |
| --- | ---: | --- | --- | --- | --- |
| `js::fast` | 101 | 101/101 | **13.69 / 33.00 / 50.91** | 1 / 1 | **8.6×** |
| `mcp::fast` | 101 | 101/101 | **83.61 / 114.06 / 137.19** | 1 / 1 | 1.4× |
| `poll::fast` (baseline) | 101 | 101/101 | 118.27 / 133.53 / 137.64 | — | 1.0× |
| `js::immediate` | 101 | 101/101 | **148.25 / 216.59 / 251.21** | 1 / 1 | **1.7×** |
| `mcp::immediate` | 101 | 101/101 | 219.67 / 299.86 / 332.74 | 1 / 1 | 1.1× |
| `poll::immediate` (baseline) | 101 | 101/101 | 246.36 / 319.16 / 344.77 | — | 1.0× |
| `js::delayed` | 101 | 101/101 | 340.37 / 408.59 / 412.55 | 9 / 13 | 0.74× (slower than 2–3 poll baseline due to bounded AX verification reads) |
| `mcp::delayed` | 101 | 101/101 | 415.11 / 483.15 / 486.07 | 10 / 13 | 0.61× |
| `poll::delayed` (baseline) | 101 | 101/101 | 252.31 / 361.87 / 367.97 | — | 1.0× |

- **Controlled fault checks:** **19 / 19 passed** (`duplicate`, `reordered`, `navigate`, `unrelated`, `ambiguous`, `getter-move`, `value`, `value-delayed`, `value-absent`, `protected`, `before`, `menu`, etc.).

### 2.3 Operator Session & Scripted Observe-Plan-Act (`operator`, run `f414ad2c01cb4aa5ad4304f40efccd61`)

| Phase / Metric | `n` | First / Value (ms) | Warm p50 (ms) | Warm p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| `read_to_planning` (early compact map ready) | 10 | 13.93 | **11.81** | **17.65** |
| `read_to_ready` (full ready snapshot) | 10 | 59.24 | 55.59 | 71.55 |
| `planning_to_ready` (overlap saved by early read) | 10 | 45.31 | 43.71 | 53.90 |
| `send_to_first_effect` | 10 | 7.88 | **7.86** | **11.69** |
| `first_to_last_effect` (4 verified presses) | 10 | 35.60 | **33.77** | **51.03** |
| `send_to_last_effect` | 10 | 43.48 | **41.63** | **62.72** |
| `read_to_last_effect` | 10 | 102.94 | **97.20** | **134.26** |
| `last_effect_to_proof` (final observation proof) | 10 | 129.29 | 108.73 | 129.77 |
| Replay: `observe_plan_act` from early read (`<1000 ms`: `28/28`) | 28 | — | **589.92** | **794.78** |
| Replay: `observe_plan_act` from ready (`<1000 ms`: `28/28`) | 28 | — | 641.44 | 850.04 |
| Replay: `measured_saving` (early read vs. ready) | 28 | — | **43.95** | **70.06** |
| Interruption: `escape_to_stop` | 1 | **8.91** | — | — |
| Interruption: `activity_to_pause` (real HID) | 1 | **0.25** | — | — |
| `closed_to_tap_removed` (7 modes: `unmonitored`, `runs`, `delays`, `escape`, `activity`, `dropped`, `last`) | 7 | **0.13–33.12** | — | — |

### 2.4 AppShot Fence Overhead, MCP Control Steps, Preview Regions, Guidance & Takeover

| Suite & Run ID | Sample Size | Key Result |
| --- | --- | --- |
| `appshot-fence` (`f6398709a50b4f7c8fec9229f536a2eb`) | `n = 100` alternating pairs vs. `standalone-v0.12.18` | `0.12.18` base: `47.9 / 60.0 ms` (p50/p95); `0.12.20` head: `47.6 / 62.1 ms`; paired added overhead: **`+0.3 ms p50 / +10.1 ms p95`**, `0` failures; `chrome` fence (`n = 20`) `45.1 / 83.3 ms`; verified `SnapshotStale` on JS restart, `AppShotRequired` (`reason: "stale"`) on MCP restart, `confidence: "unverified"` / `reuse: "revalidate"` with `rejected: ["window_changed"]` (move) and `rejected: ["attachments_changed"]` (sheet), and `ActionRequiresPhysicalInput` on `sheet_press` |
| `fast-actions` (`705eb3595be84f1897d73703c00588ba`) | 3 trials each | `observe_each_press`: **9 calls** (`938.0 ms` median) → `returned_observation`: **5 calls** (`955.7 ms`) → `control_steps` (`#224`): **2 calls** (`957.6 ms`, **4.5× fewer MCP round trips** on a 4-press stable sequence) |
| `preview-regions` (`18cad451bf3c491da980d56c75b762a5`) | 9 × 60 frames (7 dirty-rect regimes + 2 loss-injection runs; `21–40` transitions per regime) | Frame age at compare: **`11.18–27.89 ms p50 / 44.91–69.73 ms p95`**, PSNR **`37.03–41.47 dB`** vs. one-shot, **`0` missed pixels** across all 7 regimes (`caret`, `word`, `mark`, `repaint`, `sparse`, `animate`, `scroll`), `20/20` withdrawals without late delivery, `0` restarts, `Lost` status on sheet & resize |
| `guidance` (`cb9428bb74144e268d82d2b65577d41f`) | 8 paint/clear cycles + live `#132` exclusion & click-through | `first_paint_ms`: **`16.98 ms p50 / 54.37 ms p95`**, `clear_ms`: **`12.30 ms p50 / 20.06 ms p95`**, `capture_protection: service_capture_barrier`, independent `CGWindowList` panel witness above `Target`, click-through `1` hit with `focus_stolen: false`, foreign caller refused, pending decision resolved, post-close `SKY_CUA_GUIDANCE_UNKNOWN_SESSION`, `#132` window (`600×392`) and display (`110×70` marked crop on `1440×900` display) capture exclusion **`0` diff pixels** |
| `takeover` (`cb9428bb74144e268d82d2b65577d41f`) | 60 trials (`direct` + `synthetic_tap`) | Direct detect: **`84 / 208 ns`**, release **`0.14 / 0.21 ms`**; synthetic tap detect: **`0.37 / 0.88 ms`**, release **`0.47 / 2.17 ms`** |
| `effects` (`78964740974f4b88aa0fbbe18f3adc68`) | 27 attempts across feedback modes | Warm visible (`1,383.9 ms` verified), hidden (`1,186.9 ms`), unavailable (`1,188.4 ms`), stalled renderer (`2,194.1 ms` — bounded, zero deadlock), covered (`1,408.0 ms`), moved window strict refusal (`1/1` refused) |
| `native-timing` (`945c2caa1d5f462ca3d2b727a9d1844a`) | Full AppKit / Brave / Electron native matrix | `native`, `redirect`, `shortcuts` all **PASS** (`hid-hover-hover`, `hid-double-between`, `hid-drag-edge`, `hid-drag-step`, `hid-scroll-wheel`, `hid-text-text`, `hid-chord-chord`, `hid-abort_drag-none`, `hid-abort_chord-none`, `process-chord`, `process-text-text`, `process-chord-chord`, `window-click-hold`, `window-double-between`) |

---

## 3. Sustained 30-Minute Soak & Resource Growth (`operator-soak`, run `45f0204a4f54497994b55634e75b07ee`)

Ran against the exact `f311f69d` candidate archive (`sha256: a22bf404...`) on macOS `26.6.2` guest:

- **Workload:** Continuous 4-cycle rotation (`full_sequence`, `hid_interrupt_resume`, `revise_cancel_escape`, `read_only_compact_foreign`) plus periodic mid-soak `sky-cua-service` restarts, followed by a `10.1 s` idle cooldown.
- **Correctness:** `passed: true`, `failures: []`, `elapsed_seconds: 1,800.428 s`, **`3,189` cycles** (`798` `full_sequence`, `797` `hid_interrupt_resume`, `797` `revise_cancel_escape`, `797` `read_only_compact_foreign`), **`6,380 / 6,380` exact presses**, `5` restarts (`6` epochs), `max_taps_after_close: 0`, `max_held_after_close: 0`.
- **Per-epoch resource bounds (`warmup` median vs `steady_tail` median):**
  - `sky-cua-service` (6 epochs, `496–552` cycles each): steady-tail RSS `36.6–36.8 MiB` (`+3.77..+4.14 MiB` delta after warmup, plateaued across all 6 epochs), **FD count `13 -> 13` (`0.0` delta across every epoch)**, thread count `13–15 -> 15–16` (`0–3` delta).
  - `sky-cua-overlay-host` (6 epochs): steady-tail RSS `40.3–41.5 MiB` (`-1.59..+0.47 MiB` delta after warmup), FD count `10 -> 10–11` (`0–1` delta), thread count `7 -> 8` (`+1` delta).
- **Return to idle (`10.115 s` cooldown, PID `31040`):** `cpu_seconds_delta: 0.01 s` (**`0.1%` CPU**), `taps: 0`, `held: 0`, `rss_kib: 37,376` (`36.5 MiB`), `fd_count: 13` (`0.0` delta), `thread_count: 11` (`-2.0` delta from warmup).

---

## 4. Matrix Coverage, Preserved Earlier Runs, and Unmeasured Scope

### Preserved Unsuccessful First Runs (`#183` transparency rule)

Before producing the final `benchmark-wave-r3` wave (`39/39` non-consent suites green), two earlier passes on the exact same `f311f69d` archive were preserved separately without overwriting:

1. **`benchmark-wave` (dual functional guests):** `29/31` non-consent functional suites passed first try (`gestures`, `guidance`, `indexed`, `background_web`, `overlay`, `takeover`, `panel-recovery`, `display-recovery`, `cua-cancellation`, `cold`, `scroll`, `shortcuts`, `dialogs`, `dialogs-installed`, `signed-observation`, `packaging`, `upgrade-denied`, `cua-denied`, etc.). Two failed:
   - `browse`: failed at `browse.py:310` because optional `MACOS_QA_PREVIOUS_ARCHIVE` was passed as post-`browser-client.mjs` `0.12.18` (that optional check asserts upgrading from a legacy pre-`browser-client.mjs` archive).
   - `background_editor`: failed on the final WKWebView case (`Expected one text named Web editor, saw 0`) under 2-VM load at the end of a 20-suite batch.
2. **`benchmark-wave-r2` (solo guest, reusing 28 suites):** `upgrade-denied` and `background_editor` passed cleanly (`30/31` non-consent functional suites green). `browse` failed at `browse_profiles.py:171` because host `~/.local/bin/browse` (`0.5.1`) mismatched the cached `0.4.0` Browse extension.
3. **`benchmark-wave-r3` (solo guest, matched `0.4.0` `inputs/bin/browse`, reusing 29 suites):** `upgrade-denied`, `browse`, and all **8 timed solo suites** passed (**`39/39` non-consent suites passed, `0` failures**, exit `3` solely for the 4 `needs-consent` suites).

### Explicit Scope Limits & Remaining Unmeasured Items

| Area | Status on `standalone-v0.12.20` | Exact Gap / Caveat |
| --- | --- | --- |
| macOS 26.6.2 (25G83) single-display Tart guest | **Measured & verified** (`39/39` non-consent suites + 30m soak + fresh tagged `packaging`) | Guest virtual display `1440×900 @ 1x`; `overlay` and `display-recovery` test virtual topology/scale contracts in guest |
| macOS 27.x live guest | **Unmeasured in Sky Box** | No macOS 27 Tart base image is staged yet; `capture_exclusion_proven` on macOS 27+ native exclusion (`#132`) remains unverified on a live macOS 27 guest (`service_capture_barrier` is verified on macOS 26.6.2) |
| Physical multi-display / Retina mixed-scale / negative-origin / Spaces / hardware reconnect / sleep-lock (`#41`) | **Unmeasured on physical hardware** | Separate physical multi-monitor lab pass required; guest evidence must not be extrapolated to physical display wake/reconnect |
| External host-display scanout recording (`exclusion` / `guidance`) | **Not run in automated wave** | `guidance` and `overlay` proved `CGWindowList` panel stacking and `0`-diff `#132` window/display capture exclusion inside the guest; external host-display camera/scanout capture is outside Sky Box (`NOT_IN_WAVE`) |
| Consent-gated Sky Box suites (`cua-screen-only`, `upgrade`, `cua`, `launch`) | **`needs-consent` in automated wave** | No `--consent-command` was wired into `benchmark-wave-r3`; note `cua` passed with a guest specialist on PR `#247` (`#208`) immediately prior to `f311f69d`, and `cua-denied` / `upgrade-denied` passed in `benchmark-wave-r3` |
| Live paid model provider inference (`#164` / `#168`) | **Unmeasured in this gate** | No paid inference requests were used. Offline warm-planning & voice-steering benchmark is published separately in [`2026-12-operator-planning-benchmark.md`](2026-12-operator-planning-benchmark.md) |

---

## 5. Slowest Remaining Phases & Default vs. Opt-In Optimizations

### Slowest Remaining Phases

1. **Final post-action observation / screenshot proof (`last_effect_to_proof`: `108.73 ms p50 / 129.77 ms p95`; `sequence` `planned -> returned` minus `planned -> last_hit`: `~126–133 ms`):** Once all 4 verified control presses land (`41.6–52.2 ms`), capturing and encoding the concluding window AppShot dominates the remaining native time.
2. **Delayed UI effects under bounded AX verification (`checked-effects` `js::delayed`: `340.37 ms p50`, `9` AX reads p50):** When a control updates asynchronously, AX verification polls cost more than the coarse 2–3 poll (max 4) baseline (`252.31 ms p50`) in exchange for deterministic effect confirmation rather than blind sleep.
3. **Full ready observation (`read_to_ready`: `55.59 ms p50 / 71.55 ms p95`):** Early compact map (`read_to_planning`: `11.81 ms p50`) saves `43.95 ms p50 / 70.06 ms p95` when a planner starts planning before pixels finish, leaving full screenshot capture/WebP encode as the dominant pre-action cost.
4. **LLM inference & planning latency (outside native service):** As documented in [`2026-12-operator-planning-benchmark.md`](2026-12-operator-planning-benchmark.md), remote model round-trip latency remains an order of magnitude larger than native macOS execution (`~42–52 ms` for 4 verified presses).

### Enabled by Default vs. Opt-In

| Optimization | Default State in `standalone-v0.12.20` | How to Opt In / Disable |
| --- | --- | --- |
| Compact AX context & open-menu surface framing (`#179`, `mac.compact_map.v1`) | **Enabled by default** on macOS daemon (`health.capabilities`) | Clients may request full `observe` snapshots instead |
| Verified control sequences & checked post-action effects (`#178`, `#224`, `desktop_action.steps`) | **Enabled by default** when caller supplies `steps` (2–4 reversible controls) or `mac_sequence` | Omit `steps` to use single-action `desktop_action` |
| Warm display-routed preview & expiring thumbnails (`#176`) | **Enabled by default** for operator sessions / preview subscriptions | Use one-shot `observe` / `capture_desktop` without preview subscription |
| Hardened takeover monitor (500 ms timeout, 20 Hz health checks, PR `#238`) | **Enabled by default** during operator runs | Not user-disabled on operator mutation paths (safety invariant) |
| Public guide-only annotations (`#180`, `mac.guidance.v1`, `desktop_guidance`) | **Opt-in per caller** (advertised independently of `MAC_CUA_CAPABILITIES`; zero idle panels or side effects when unused) | Do not open a guidance session; older daemons lacking `mac.guidance.v1` fail closed at capability negotiation |
| Pinned `panic = "unwind"` + portable Apple Silicon baseline CPU (`#216`) | **Enabled by default** in `.cargo/config.toml` and `scripts/build_plugin.py` | Applies to all Darwin standalone builds |

---

## 6. Reproducibility, Capability Downgrade, and Rollback Runbook

### Reproduce the Candidate, Wave, Soak, and Release Verification

```bash
# 1. Build candidate from parent commit f311f69d (use Python 3.14+ with -B)
python3 -B install.py build

# 2. Run the full 100-rep benchmark wave (solo quiet host for timed suites)
MACOS_QA_CHROMIUM_APP="/Applications/Brave Browser.app" \
MACOS_QA_ELECTRON_ZIP="<path/to/electron.zip>" \
MACOS_QA_BROWSE_CHROMIUM_APP="<path/to/Google Chrome for Testing.app>" \
MACOS_QA_BROWSE_EXTENSION="<path/to/Browse>" \
MACOS_QA_BROWSE_BINARY="<path/to/matched-0.4.0/browse>" \
MACOS_QA_CODEX_BINARY="$(command -v codex)" \
MACOS_QA_NODE_ONLY="<path/to/node-only.tar.gz>" \
MACOS_QA_FENCE_BASE="<path/to/standalone-v0.12.18/sky-cua-darwin-arm64.tar.gz>" \
python3 -B scripts/macos_qa/run_wave.py --benchmark --max-functional-guests 1 \
  --archive dist/sky-cua-darwin-arm64.tar.gz \
  --expected f311f69de23ae037d303eb1d6f72de3aacf5c9db \
  --output /tmp/sky-cua-0.12.20-wave

# 3. Run opt-in 30-minute operator soak against the same archive
MACOS_QA_ARCHIVE=dist/sky-cua-darwin-arm64.tar.gz \
MACOS_QA_SOAK_SECONDS=1800 \
MACOS_QA_SUITE=operator-soak \
~/.agents/skills/sky-box/scripts/sky-box test -- operator-soak

# 4. Verify tagged standalone-v0.12.20 against candidate + guest receipts
python3 -B scripts/verify_darwin_release.py \
  --archive <tagged/sky-cua-darwin-arm64.tar.gz> \
  --expected standalone-v0.12.20 \
  --receipt <tagged-guest-archive.json> \
  --candidate-archive <candidate/sky-cua-darwin-arm64.tar.gz> \
  --candidate-receipt <candidate-guest-archive.json>
```

### Rollback, Capability Downgrade, and Safe Recovery Without Replay

1. **Rollback to `standalone-v0.12.18` (verified in isolated home):**
   - Stop any active operator or guidance session cleanly and quit the running `sky-cua-service` daemon (quit `Sky CUA Service` in Activity Monitor or run `pkill -TERM -x sky-cua-service`) so no in-flight action is replayed across daemon versions.
   - Extract the verified prior archive (`standalone-v0.12.18`, `sha256: 80f2b123fe5914a150d44c15452703aa2caab1c1806768038854d1a5e025c149`) and run `python3 -B install.py install`.
   - Re-verify the installed tree with `python3 -B scripts/verify_darwin_release.py --archive <0.12.18.tar.gz> --expected standalone-v0.12.18 --installed-root ~/.local/share/sky-cua` and confirm `sky-cua-client doctor`.
   - Restore forward to `standalone-v0.12.20` using the same procedure with `standalone-v0.12.20` (`sha256: 2a559581d4eb2a5f9b5ac3dea6c7e50154fc8c94aacae102bb96aa7f2561c6d4`). Both transitions (`0.12.18 -> 0.12.20 -> 0.12.18 -> 0.12.20`) passed full file-by-file verification in an isolated home.
2. **Capability downgrade (new client vs. older daemon):**
   - `mac.guidance.v1`, `mac.operator_session.v1`, and `mac.compact_map.v1` are all explicitly capability-negotiated against `health.capabilities` in Rust CLI (`sky-cua-client`), MCP (`sky-cua-mcp`), and JS (`@heliasar/sky-cua`). Connecting a `0.12.20` client to a `0.12.18` daemon refuses `mac_guidance` before sending any mutation or overlay command and never replays aborted writes.
   - Connecting an older `0.12.18` client to a `0.12.20` daemon remains wire-compatible because `mac_guidance`, `desktop_action.steps`, and `operator` capabilities are strictly additive.
3. **Recovery without replay:**
   - Any post-write disconnect, cancellation, takeover interruption, or daemon restart returns `SKY_CUA_ACTION_OUTCOME_UNKNOWN` (or `SnapshotStale` after restart/window change) and requires a fresh observation before issuing any new mutation.
