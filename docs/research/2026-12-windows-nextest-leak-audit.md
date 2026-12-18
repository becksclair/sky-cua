# Windows nextest leak audit (`#60`)

**Date:** 2026-12-18 · **Issue:** [#60](https://github.com/becksclair/sky-cua/issues/60)
**Decision:** No reproducible repository-side leak was found. Both flagged tests are pure in-process tests, and the Windows-only test that spawns a child reaps it. The intermittent ARM64 warnings match a runner/nextest pipe-close timing artifact, so the leak detector and retries stay unchanged. Close `#60` under its checklist item 3 with the evidence and reopen conditions below.

## Executive summary

- **Flagged tests are spawn-free and handle-free on Windows.**
  - `provenance_env_override_still_wins_over_client_info` (`crates/sky-cua-mcp/src/mcp_server.rs:1377`) only builds a JSON value, normalizes a caller label, and matches an enum in memory.
  - `blank_capture_frames_require_at_least_995_per_mille` (`crates/sky-cua-windows/src/backend.rs:2419`) only writes a stack byte array and calls the pure `detect_blank_rgb_frame` helper.
  - Neither test starts a thread, Tokio task, process, socket, pipe, or Win32 handle; neither calls its binary's production I/O paths.
- **Hosted Windows x64 never showed the warning.**
  - Run [48947641580](https://github.com/becksclair/sky-cua/actions/runs/48947641580) (`a06d9c7ff`, 2026-12-12) ran the same 764-test inventory as the ARM64 observation: **764 passed, 0 skipped, 0 leaky**, including both target tests.
  - The 50 most recent `rust.yml` runs (2026-12-17 through 2026-12-18) contained 49 executing `windows-test` jobs and **50,508 test executions with zero `LEAK`/`leaky`/`leaked` output**. Both target tests passed in every executing job.
- **No Windows 11 ARM64 host was available for a repeat.** The warning was therefore not re-observed or instrumented on ARM64, and the exact holder of the delayed stdout/stderr pipe was not captured. Hosted Windows x64 CI only runs default parallel concurrency (`num-cpus`), not `--test-threads=1`; the only Windows single-thread evidence remains the non-reproducing ARM64 rerun already reported in `#60`. That uncertainty is recorded in the reopen conditions rather than treated as resolved.

## Hosted Windows x64 vs ARM64 comparison

| Dimension | Windows 11 ARM64 (`#60` observation) | Hosted Windows x64 (`windows-test`; named `windows` on 2026-12-12) |
| --- | --- | --- |
| Runner | Local Windows 11 ARM64 | GitHub-hosted `windows-latest`: `windows-2025-vs2026`, Microsoft Windows Server 2025 `10.0.26100` Datacenter, x64 |
| Rust | Not recorded in `#60` | Pinned `1.99.1` from `rust-toolchain.toml`; `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `x86_64-pc-windows-msvc` |
| cargo-nextest | Not recorded in `#60`; leak timeout/result not recorded | Installed unpinned by `taiki-e/install-action@v2`: `0.9.154 (9849ad241 2026-12-14)` in the 2026-12-17/18 sweep; `0.9.152 (26ebeda79 2026-11-13)` in the 2026-12-12 764-test run |
| Command | Full workspace-equivalent run at 4 test threads; a nine-test serial selection; full single-thread rerun and ten-test rerun | `just verify-rust-test-windows` → `cargo nextest run --workspace --exclude sky-cua-linux --exclude sky-cua-cosmic-helper --exclude sky-cua-input-helper` |
| Profile / leak settings | CI profile reported by `#60`; detector/retries not tuned | `NEXTEST_PROFILE=ci`; `.config/nextest.toml` `[profile.ci]` only sets `fail-fast = false`. No `leak-timeout` override (upstream default 200 ms in 0.9.152/0.9.154, leaky result passes), no retries configured (default 0) |
| Concurrency | 4 test threads; also serial (`1`) selection | No `test-threads`/`--test-threads` override; nextest default `num-cpus`, parallel only (no hosted single-thread job). The resolved worker count is not printed in job logs (`Starting N tests across M binaries`); GitHub-hosted standard Windows runners provide 4 vCPUs |
| Test inventory | 764 tests, no skips | 764 tests across 13 binaries at `a06d9c7ff`; 1068 tests across 19 binaries at `f311f69d` / current `main` |
| Flagged tests | `provenance_env_override_still_wins_over_client_info` leaky at 4 threads; `blank_capture_frames_require_at_least_995_per_mille` leaky in nine-test serial selection | Both `PASS` in every executing job; 0 leak annotations |
| Leak result | Two isolated `LEAK` warnings on different tests; no assertion failures; neither repeated in full single-thread run or ten-test rerun | 0 leaks in 50,508 test executions across 49 jobs; 0 leaks in the 764-test run; one sampled job failed at compile time before nextest started |

### Inventory history

`#60` was filed on 2026-12-12 with 764 tests. The hosted run at `a06d9c7ff` that morning matches that count exactly:

- `Starting 764 tests across 13 binaries`
- `Summary [   6.996s] 764 tests run: 764 passed, 0 skipped`
- `PASS ... sky-cua-client::bin/sky-cua-client mcp_server::tests::provenance_env_override_still_wins_over_client_info`
- `PASS ... sky-cua-windows backend::tests::blank_capture_frames_require_at_least_995_per_mille`

The crate split in `64ebf5e0` (#221, 2026-12-16) moved the provenance test verbatim into `sky-cua-mcp`; later test additions brought hosted x64 to 1068 tests across 19 binaries. Current per-binary counts: `sky-cua-mcp` 336, `sky-cua-windows` 42, `sky-cua-client::bin/sky-cua-client` 38, and `sky-cua-client::mcp_initialization` 1. The 764 vs 1068 difference is therefore revision drift, not missing platform coverage.

### Recent 50-run sweep

Sampled all 50 `rust.yml` runs from 2026-12-17T13:52:38Z through 2026-12-18T04:54:33Z:

- 50/50 contained a `windows-test` job on `windows-2025-vs2026` x64.
- 49/50 executed nextest (run `50083536873` failed compiling `sky-cua-overlay-host` before nextest).
- 49/49 executing jobs used Rust `1.99.1 x86_64-pc-windows-msvc` and cargo-nextest `0.9.154`.
- Total tests executed: **50,508** (992–1068 per run as the branch changed); all passed with 0 skipped.
- Contains `LEAK`, `leaky`, `leaked`, or `leak`: **0 logs**.
- Both target tests `PASS` in all 49 executing jobs.

## Code and binary audit

### `provenance_env_override_still_wins_over_client_info`

Path (`crates/sky-cua-mcp/src/mcp_server.rs`):

1. `json!` allocates an in-memory `serde_json::Value`.
2. `browser_caller_provenance` (`mcp_server.rs:724`) trims/truncates the declaration, calls `mcp_client_info` (`mcp_server.rs:771`) to read JSON string fields, normalizes through `BrowserCallerKind::from_provenance_label` (`crates/sky-cua-platform/src/model/browser.rs:41`), and returns plain owned structs.
3. No call to `new_mcp_connection_id`, `serve`, `preflight`, or tool dispatch; no atomic/thread-local mutation, environment read, filesystem access, thread, Tokio runtime task, process, pipe, socket, or Win32 handle.

### `blank_capture_frames_require_at_least_995_per_mille`

Path (`crates/sky-cua-windows/src/backend.rs`):

1. The test (`backend.rs:2419`) builds `[value; 200 * 3]` on the stack and mutates two bytes.
2. `detect_blank_rgb_frame` (`backend.rs:1331`) uses `as_chunks::<3>()`, two counters, and an `f64` threshold calculation.
3. No `ensure_dpi_awareness`, GDI `CreateCompatibleDC`/`BitBlt`/`DeleteObject`, window enumeration, environment/global state, filesystem, thread, task, process, pipe, socket, or Win32 handle.

### Enclosing test binaries and dependencies

- **`sky-cua-mcp`** (library test target on Windows, 336 tests):
  - Only `Command::new` in the crate is `browser_rank_models/terra.rs:136` for the Codex CLI. Tests that exercise it are `#[cfg(unix)]` and are not compiled on Windows; the remaining terra tests use pure catalog/schema/event helpers.
  - Production `tokio::spawn`/`spawn_blocking` calls in `mcp_server.rs` belong to `serve`/request dispatch and are unreached by these tests. The nine `#[tokio::test]` frame tests use in-memory `Cursor`/`Vec` readers and writers on default current-thread runtimes.
  - File tests use scoped temp files only; no named pipes, sockets, child processes, or background threads.
- **`sky-cua-windows`** (library test target, 42 Windows tests):
  - 25 backend tests use pure helpers; 14 UIA tests use pure data transforms and never initialize COM (`CoInitializeEx`/`CoUninitialize` are unreached); 2 session-presence tests inject `MockPowerRequestApi`/`MockPowerRequestHandle` and never call `PowerCreateRequest`/`CloseHandle`; 1 pixels test writes/removes temp PNGs.
  - No `std::process`, `Command`, socket, named-pipe, or listener APIs in the crate. Production capture `spawn_blocking` and the `DPI_AWARENESS: Once` are unreached by tests.
- **`sky-cua-client`** (38 bin tests + 1 integration test on Windows):
  - Bin tests are pure CLI parsing/formatting and temp-file log rotation.
  - `tests/mcp_initialization.rs` is the only Windows-compiled workspace test that spawns a child: it launches `sky-cua-client.exe mcp` with piped stdio, sends three requests, drops stdin, and calls `child.wait_with_output()` before asserting. The invalid-policy path exits in `mcp_server::preflight()` before `ServiceClient::connect_or_spawn()`, so no service child is spawned and the test child is reaped. This integration test did not exist at `a06d9c7ff` (the 764-test ARM64-era revision), so no Windows-compiled test in that workspace spawned a child process then.
  - Spawn-based client tests (`service_launcher::tests`, `daemon_singleton`, `isolated_desktop`, `launch_environment::tests`, `staged_mcp`) are `#[cfg(unix)]`/Linux/macOS-only and excluded on Windows.
- **Shared crates:** `sky-cua-platform::process` reader-thread tests and `test_support::write_executable` are Unix-only; `sky-cua-model-client` transport tests bind a loopback listener and join their server thread (no child process); `sky-cua-overlay-host` session tests are Unix-only; `sky-cua-service` Unix overlay/socket tests are `#[cfg(unix)]` and Windows tests use in-process mocks; `sky-cua-browser`/`sky-cua-phone` compile only unsupported stubs on Windows. Any test-local threads or Tokio tasks are inside the test process and do not survive process exit.

## Interpretation

Nextest's leak detector waits up to `leak-timeout` for the test process's stdout/stderr capture pipes to reach EOF after the test process exits; it does not audit process or handle ownership. If EOF is delayed past the deadline, the passing test is marked `LEAK`/leaky. The default timeout is 200 ms in 0.9.152/0.9.154, and this repository does not override it or configure retries.

A spawn-free, handle-free test process cannot intentionally hold its capture pipe open after exit. The two isolated ARM64 warnings on different tests, absence of assertion failures, non-reproduction in single-thread and ten-test reruns, and 0/50,508 leaks on hosted x64 are consistent with a runner/nextest pipe-close timing artifact rather than a repository defect. Upstream tracks the same class of spawn-free leaky reports under [nextest#1469](https://github.com/nextest-rs/nextest/issues/1469) (Windows parallel load; maintainers noted antivirus/filter drivers or pipe-close timing and suggested diagnostics/timeout changes) and [nextest#3704](https://github.com/nextest-rs/nextest/issues/3704) (macOS load). Nextest on Windows does not take its Unix pipe-inheritance spawn lock because Rust std serializes `CreateProcess`; the exact ARM64 pipe holder was not captured here.

No code or test change is justified: the flagged code has no child process, handle, or pipe to fix, and the leak detector and retries remain unchanged.

## Decision and reopen conditions

`#60` acceptance item 3 allows fixing a reproducible cause **or** documenting evidence for a runner-specific issue and the conditions to reopen. The evidence here supports the second path. The issue can close even though an ARM64 repeat was not performed; the unperformed ARM64 single-thread/parallel repeat is the first action if new evidence warrants reopening.

Reopen `#60` if any of the following occurs:

1. Any Windows nextest run reports `LEAK`, `leaky`, or `LEAK-FAIL` for `provenance_env_override_still_wins_over_client_info`, `blank_capture_frames_require_at_least_995_per_mille`, or another test that the audit confirms spawns no child process.
2. The warning reproduces under either ordinary parallel or single-thread (`-j1`/`--test-threads=1`) scheduling with `NEXTEST_PROFILE=ci`. Record: exact commit SHA, runner OS/build/architecture and virtualization/host details, Rust toolchain, cargo-nextest version, full command, profile, test-thread count, effective leak timeout/result, and full nextest output.
3. A real report includes handle ownership evidence: an instrumented nextest/wrapper build or ETW/Process Monitor capture showing when stdout/stderr pipe EOF occurs relative to test-process exit (upstream's USDT probe is not available on Windows, and its `time_to_close_fds_nanos` probe field is `None` at a leak verdict); Process Explorer/`handle`/process-start-time evidence naming the holder of the test's capture pipe write end; the test process and any child/grandchild lifetime (including `conhost` or service children); and whether changing only the diagnostic leak timeout removes the warning. Capture this on the affected ARM64 host before changing repository config.
4. A future change adds process spawning, background threads that outlive tests, or Win32 handle/pipe ownership to `sky-cua-mcp`, `sky-cua-windows`, `sky-cua-client`, or a shared dependency used by these tests.
5. A Windows ARM64 CI runner becomes available and exercises the workspace; compare its inventory/toolchain/nextest version against hosted x64, including the historical 764-test commit `a06d9c7ff` if reproducing the original report.

## Verification performed

- Read-only `gh` inspection of `rust.yml` logs for the 50-run sweep and the 2026-12-12 764-test run.
- Code audit of both tests, enclosing binaries, nextest config, and Windows-compiled test targets across the workspace.
- Local Linux x64 spot check with `NEXTEST_PROFILE=ci cargo nextest run -p sky-cua-mcp --lib` at default and `--test-threads 1` for `provenance_env_override_still_wins_over_client_info`: passed 1/1 both ways. `blank_capture_frames_...` is Windows-only (`backend` module is `#[cfg(target_os = "windows")]`), so it could not execute on Linux; hosted Windows x64 executed it in all 49 sampled jobs and the 764-test run.
- Hosted Windows x64 was not repeated with `--test-threads=1`; its 49 executing jobs use the default parallel configuration. Windows single-thread evidence is limited to the non-reproducing ARM64 rerun reported in `#60`.
