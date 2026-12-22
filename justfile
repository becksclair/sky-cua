release: verify
    python3 install.py release --patch
    python3 install.py install

# Fast headless verification: every lane in parallel.
verify:
    python3 scripts/verify_lanes.py all

# Inner-loop verification: only the lanes, crates and packages that differ from `base`.
verify-changed base="origin/main":
    python3 scripts/verify_lanes.py changed {{ quote(base) }}

# The Python and JS lanes read this build. Set SKY_CUA_BROWSER_USE_BUILT=1 once it exists.
build-browser-use:
    cd packages/browser-use && bun install --frozen-lockfile && bun run build

[linux]
verify-rust: verify-rust-linux

[macos]
verify-rust: verify-rust-macos

[windows]
verify-rust: verify-rust-windows

# sky-cua-linux and sky-cua-cosmic-helper need GStreamer and Wayland system
# libraries, so they build only on Linux.
macos_rust_packages := "--workspace --exclude sky-cua-linux --exclude sky-cua-cosmic-helper"
windows_rust_packages := macos_rust_packages + " --exclude sky-cua-input-helper"

use_sccache := 'if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then export RUSTC_WRAPPER=sccache; fi'

# rustfmt needs no system libraries, so formatting covers every crate on every system.
verify-rust-fmt:
    cargo fmt --check

verify-rust-clippy-linux:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ use_sccache }}
    cargo clippy --workspace --all-targets -- -D warnings
    cargo tree --workspace --locked --offline --edges features --invert atspi-connection --depth 5 | awk '
        /atspi-connection feature "(default|p2p)"/ { print; forbidden=1 }
        /atspi-connection feature "wrappers"/ { found=1 }
        END { exit forbidden || !found }
    '

verify-rust-test-linux:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ use_sccache }}
    cargo nextest run --workspace

verify-rust-clippy-macos:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ use_sccache }}
    cargo clippy {{ macos_rust_packages }} --all-targets -- -D warnings

verify-rust-test-macos:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ use_sccache }}
    cargo nextest run {{ macos_rust_packages }}

verify-rust-clippy-windows:
    cargo clippy {{ windows_rust_packages }} --all-targets -- -D warnings

verify-rust-test-windows:
    cargo nextest run {{ windows_rust_packages }}

verify-rust-linux: verify-rust-fmt verify-rust-clippy-linux verify-rust-test-linux

verify-rust-macos: verify-rust-fmt verify-rust-clippy-macos verify-rust-test-macos

verify-rust-windows: verify-rust-fmt verify-rust-clippy-windows verify-rust-test-windows

_verify-python *pytest_args:
    #!/usr/bin/env bash
    set -euo pipefail
    # Sync once serially so concurrent uv invocations never contend on .venv
    # or rewrite uv.lock from user-local uv.toml settings.
    if [ -n "${UV_LOCKED:-}" ]; then
        uv run true
    else
        uv run --frozen true
    fi

    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    run_check() {
        local name="$1"; shift
        "$@" >"$tmp/$name.log" 2>&1
    }

    names=(ruff-format ruff-check ty-check pytest)
    pids=()
    run_check ruff-format uv run --no-sync ruff format --check scripts & pids+=("$!")
    run_check ruff-check  uv run --no-sync ruff check scripts & pids+=("$!")
    run_check ty-check    uv run --no-sync ty check scripts & pids+=("$!")
    run_check pytest      uv run --no-sync pytest -n auto --dist worksteal {{ pytest_args }} & pids+=("$!")

    rc=0
    for i in "${!pids[@]}"; do
        name="${names[$i]}"
        if ! wait "${pids[$i]}"; then
            rc=1
            echo "=== $name FAILED ==="
            cat "$tmp/$name.log"
        fi
    done

    if [ "$rc" -eq 0 ]; then
        tail -n 3 "$tmp/pytest.log"
    fi
    exit "$rc"

verify-python:
    just _verify-python --ignore=scripts/test_browser_control_acceptance.py

verify-python-full:
    just _verify-python

# All packages, or only the named ones: `just verify-js packages/sky-cua-js`.
# Browser tests import the runtime, and runtime tests read the built browser client.
verify-js *packages:
    #!/usr/bin/env bash
    set -euo pipefail
    wait_all() {
        local pid result=0
        for pid in "$@"; do
            wait "$pid" || result=$?
        done
        return "$result"
    }

    run_sharded_bun_tests() {
        local dir="$1" shards="$2"
        bun -e '
            import { readdirSync, statSync } from "node:fs";
            import { join } from "node:path";

            const root = process.argv[1];
            const shardCount = Number(process.argv[2]);
            const testPattern = /(?:[._](?:test|spec))\.(?:[cm]?[jt]sx?)$/;
            const files = [];

            const walk = (dir) => {
                for (const entry of readdirSync(dir, { withFileTypes: true })) {
                    const full = join(dir, entry.name);
                    if (entry.isDirectory()) {
                        walk(full);
                    } else if (entry.isFile() && testPattern.test(entry.name)) {
                        files.push({ path: `./${full}`, size: statSync(full).size });
                    }
                }
            };
            walk(root);
            if (files.length === 0) {
                console.error(`No test files discovered under ${root}`);
                process.exit(1);
            }

            // Sort largest first and snake-distribute across shards so heavy suites run concurrently.
            files.sort((a, b) => b.size - a.size || a.path.localeCompare(b.path));
            const buckets = Array.from({ length: Math.min(shardCount, files.length) }, () => []);
            files.forEach((file, idx) => {
                const cycle = Math.floor(idx / buckets.length);
                const slot = idx % buckets.length;
                const bucket = cycle % 2 === 0 ? slot : buckets.length - 1 - slot;
                buckets[bucket].push(file.path);
            });

            const assigned = buckets.reduce((sum, b) => sum + b.length, 0);
            if (assigned !== files.length) {
                console.error(`Shard count mismatch: assigned ${assigned} of ${files.length}`);
                process.exit(1);
            }

            // Many of these start a real kernel, which can pass the 5 s default on a busy host.
            const procs = buckets.map((bucket) =>
                Bun.spawn(["bun", "test", "--timeout=20000", ...bucket], { stdout: "pipe", stderr: "pipe" })
            );
            const results = await Promise.all(
                procs.map(async (proc, idx) => {
                    const [stdout, stderr, code] = await Promise.all([
                        new Response(proc.stdout).text(),
                        new Response(proc.stderr).text(),
                        proc.exited,
                    ]);
                    return { idx, files: buckets[idx].length, stdout, stderr, code };
                })
            );

            let failed = false;
            for (const r of results) {
                if (r.code !== 0) {
                    failed = true;
                    console.error(`=== ${root} shard ${r.idx + 1}/${buckets.length} FAILED (exit ${r.code}) ===`);
                    if (r.stdout) process.stderr.write(r.stdout);
                    if (r.stderr) process.stderr.write(r.stderr);
                }
            }
            if (failed) process.exit(1);
            console.log(`${root}: passed ${files.length} test files across ${buckets.length} shards`);
        ' "$dir" "$shards"
    }

    installs=()
    for dir in packages/browser-use packages/sky-cua-js runtime/cua-node; do
        if [ "$dir" = "packages/browser-use" ] && [ "${SKY_CUA_BROWSER_USE_BUILT:-}" = "1" ]; then
            continue
        fi
        (cd "$dir" && bun install --frozen-lockfile) &
        installs+=("$!")
    done
    if [ "${#installs[@]}" -gt 0 ]; then
        wait_all "${installs[@]}"
    fi
    if [ "${SKY_CUA_BROWSER_USE_BUILT:-}" != "1" ]; then
        (cd packages/browser-use && bun run build)
    fi

    verify_browser_use() {
        cd packages/browser-use
        bun run typecheck & types=$!
        bun run test & tests=$!
        wait_all "$types" "$tests"
    }
    verify_sky_cua_js() {
        cd packages/sky-cua-js
        bun run build
        bun run typecheck & types=$!
        bun test test & tests=$!
        wait_all "$types" "$tests"
    }
    verify_cua_node() {
        cd runtime/cua-node
        bun run build
        bun run typecheck & jobs=("$!")
        for suite in contracts production compliance; do
            bun test "./$suite" &
            jobs+=("$!")
        done
        run_sharded_bun_tests test 4 &
        jobs+=("$!")
        wait_all "${jobs[@]}"
    }

    read -r -a packages <<<"{{ packages }}"
    suites=()
    for package in "${packages[@]:-all}"; do
        case $package in
            all) suites=(verify_browser_use verify_sky_cua_js verify_cua_node) ;;
            packages/browser-use) suites+=(verify_browser_use) ;;
            packages/sky-cua-js) suites+=(verify_sky_cua_js) ;;
            runtime/cua-node) suites+=(verify_cua_node) ;;
            *) echo "unknown JS package: $package" >&2; exit 2 ;;
        esac
    done
    running=()
    for suite in "${suites[@]}"; do
        ("$suite") & running+=("$!")
    done
    wait_all "${running[@]}"

# Skips (exit 0 with a message) when no JDK is available. Prefers mise-pinned JDK (mise.toml) when available.
verify-kotlin:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v mise >/dev/null 2>&1; then
        if ! mise x -- java -version >/dev/null 2>&1; then
            echo "verify-kotlin: no JDK found, skipping companion unit tests"; exit 0
        fi
        mise x -- ./android/phone-companion/gradlew -p android/phone-companion :app:testDebugUnitTest --console=plain
    else
        if [ -z "${JAVA_HOME:-}" ] && ! command -v java >/dev/null; then
            echo "verify-kotlin: no JDK found, skipping companion unit tests"; exit 0
        fi
        ./android/phone-companion/gradlew -p android/phone-companion :app:testDebugUnitTest --console=plain
    fi

# Runs the COSMIC desktop smoke suite. Skips cleanly (exit 0) when no live
# desktop session is available, so headless CI containers stay green.
verify-cosmic-smokes:
    python3 scripts/run_cosmic_smokes.py --skip-if-no-desktop --json

# Runs live probes and desktop MCP checks only in the worktree's Sky Box guest.
# See docs/research/2026-12-macos-desktop-probes.md for the two engine runtimes.
[macos]
verify-macos-smokes suite="all" *args:
    MACOS_QA_SUITE={{quote(suite)}} ~/.agents/skills/sky-box/scripts/sky-box test -- {{quote(suite)}} {{args}}
