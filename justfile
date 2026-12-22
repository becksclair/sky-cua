release: verify
    python3 install.py release --patch
    python3 install.py install

# Fast headless verification: Rust + Python + JS + Kotlin (when JDK available) in parallel.
verify:
    #!/usr/bin/env bash
    set -euo pipefail
    # Build packages/browser-use once up front so verify-python and verify-js
    # never race on packages/browser-use/build/.
    if command -v bun >/dev/null 2>&1; then
        (cd packages/browser-use && bun install --frozen-lockfile >/dev/null && bun run build >/dev/null)
        export SKY_CUA_BROWSER_USE_BUILT=1
    fi

    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    lanes=(verify-rust verify-python verify-js verify-kotlin)
    pids=()
    start_all="$(python3 -c 'import time; print(time.monotonic())')"

    for lane in "${lanes[@]}"; do
        (
            t0="$(python3 -c 'import time; print(time.monotonic())')"
            status=0
            just "$lane" >"$tmp/$lane.log" 2>&1 || status=$?
            t1="$(python3 -c 'import time; print(time.monotonic())')"
            python3 -c "print(f'{$t1 - $t0:.1f}s')" >"$tmp/$lane.time"
            echo "$status" >"$tmp/$lane.rc"
            exit "$status"
        ) &
        pids+=("$!")
    done

    overall=0
    for pid in "${pids[@]}"; do
        wait "$pid" || overall=1
    done

    total="$(python3 -c "import time; print(f'{time.monotonic() - $start_all:.1f}s')")"
    echo "=== verify summary (wall: $total) ==="
    for lane in "${lanes[@]}"; do
        rc="$(cat "$tmp/$lane.rc")"
        elapsed="$(cat "$tmp/$lane.time")"
        if [ "$rc" -eq 0 ]; then
            printf "  [PASS %6s] %s\n" "$elapsed" "$lane"
        else
            printf "  [FAIL %6s] %s (exit %s)\n" "$elapsed" "$lane" "$rc"
        fi
    done

    if [ "$overall" -ne 0 ]; then
        for lane in "${lanes[@]}"; do
            rc="$(cat "$tmp/$lane.rc")"
            if [ "$rc" -ne 0 ]; then
                echo ""
                echo "=== $lane output (exit $rc) ==="
                cat "$tmp/$lane.log"
            fi
        done
    fi
    exit "$overall"

# Inner-loop verification: runs only the checks affected by changes vs `base`.
verify-changed base="origin/main":
    #!/usr/bin/env bash
    set -euo pipefail
    python3 - {{ quote(base) }} <<'PY'
    from __future__ import annotations

    import concurrent.futures
    import json
    import os
    import platform
    import shlex
    import shutil
    import subprocess
    import sys
    import time
    from pathlib import Path

    base = sys.argv[1]
    root = Path.cwd()

    def git_lines(*args: str) -> list[str]:
        res = subprocess.run(["git", *args], capture_output=True, text=True)
        if res.returncode != 0:
            return []
        return [line.strip() for line in res.stdout.splitlines() if line.strip()]

    ref_ok = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", base],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ).returncode == 0
    if not ref_ok:
        print(f"verify-changed: unknown base ref {base!r}", file=sys.stderr)
        raise SystemExit(2)

    merge_base = subprocess.check_output(
        ["git", "merge-base", base, "HEAD"],
        text=True,
    ).strip()

    changed = sorted(
        set(git_lines("diff", "--name-only", merge_base))
        | set(git_lines("diff", "--name-only", "--cached"))
        | set(git_lines("ls-files", "--others", "--exclude-standard"))
    )

    if not changed:
        print(f"verify-changed: no changes vs {base} ({merge_base[:8]})")
        raise SystemExit(0)

    print(f"verify-changed: {len(changed)} changed file(s) vs {base} ({merge_base[:8]})")

    os_name = platform.system().lower()
    excluded_crates: set[str] = set()
    if os_name == "darwin":
        excluded_crates = {"sky-cua-linux", "sky-cua-cosmic-helper"}
    elif os_name == "windows":
        excluded_crates = {"sky-cua-linux", "sky-cua-cosmic-helper", "sky-cua-input-helper"}

    full_rust_triggers = (
        "Cargo.toml",
        "Cargo.lock",
        ".cargo/",
        "rust-toolchain.toml",
        ".config/nextest.toml",
        "bin/sky-cua-client",
        "resources/",
        "packages/browser-use/fixtures/",
        "docs/runtime/fixtures/phone-control-v2/",
        "justfile",
        ".github/workflows/rust.yml",
        ".github/workflows/ci.yml",
    )
    # Mirror .github/workflows/ci.yml so contract tests always run when
    # their inputs change.
    python_watched_prefixes = (
        "scripts/",
        "packages/",
        "runtime/",
        "skills/",
        "resources/",
        "opencode/resources/app-instructions/",
        "goals/",
        "specs/",
        "prds/",
        "rfcs/",
        "archive/plans/",
        "assets/",
        "bin/",
        "android/phone-companion/app/src/main/java/com/skycua/phonecompanion/",
        "android/phone-companion/app/src/test/resources/overlay/",
        "docs/",
        "plans/",
        ".agents/",
        ".cargo/",
        ".config/",
        ".github/workflows/",
        ".codex-plugin/",
        ".claude-plugin/",
        "crates/",
    )
    python_watched_files = (
        "pyproject.toml",
        "uv.lock",
        "install.py",
        "justfile",
        ".mcp.json",
        "opencode/.mcp.json",
        "Cargo.toml",
        "Cargo.lock",
        "mise.toml",
    )
    kotlin_triggers = (
        "android/",
        "docs/runtime/fixtures/phone-control-v2/",
        "resources/overlay/",
    )

    def is_python_watched(p: str) -> bool:
        return (
            p in python_watched_files
            or p.startswith(python_watched_prefixes)
            or p.endswith(".md")
            or (p.startswith("android/phone-companion/") and p.endswith(".kts"))
        )

    def is_script_test_file(p: str) -> bool:
        path = Path(p)
        return (
            p.startswith("scripts/")
            and p.endswith(".py")
            and path.exists()
            and (path.name.startswith("test_") or path.name.endswith("_test.py"))
        )

    run_full_rust = any(
        p == t or (t.endswith("/") and p.startswith(t))
        for p in changed
        for t in full_rust_triggers
    )
    changed_crates = {
        Path(p).parts[1]
        for p in changed
        if p.startswith("crates/") and len(Path(p).parts) >= 2
    }

    python_watched_changes = [p for p in changed if is_python_watched(p)]
    only_py_tests = bool(python_watched_changes) and all(
        is_script_test_file(p) for p in python_watched_changes
    )
    run_full_python = bool(python_watched_changes) and not only_py_tests
    changed_py_tests = python_watched_changes if only_py_tests else []

    run_full_js = any(
        p.startswith(("packages/browser-use/", "resources/"))
        or p in ("justfile", ".github/workflows/js.yml", ".github/workflows/ci.yml", "crates/sky-cua-platform/tests/fixtures/service-protocol-cua-js.json")
        for p in changed
    )
    js_sdk_changed = any(p.startswith("packages/sky-cua-js/") for p in changed)
    js_runtime_changed = any(p.startswith("runtime/cua-node/") for p in changed)

    run_kotlin = any(
        p.startswith(t) for p in changed for t in kotlin_triggers
    )

    env = os.environ.copy()
    if not env.get("RUSTC_WRAPPER") and shutil.which("sccache"):
        env["RUSTC_WRAPPER"] = "sccache"

    if (run_full_python or changed_py_tests or js_runtime_changed or run_full_js) and shutil.which("bun"):
        subprocess.run(
            ["bash", "-c", "set -euo pipefail; cd packages/browser-use; bun install --frozen-lockfile >/dev/null; bun run build >/dev/null"],
            cwd=root,
            check=True,
        )
        env["SKY_CUA_BROWSER_USE_BUILT"] = "1"

    tasks: list[tuple[str, list[str]]] = []

    if run_full_rust:
        tasks.append(("rust (full)", ["just", "verify-rust"]))
    elif changed_crates:
        meta = json.loads(
            subprocess.check_output(
                ["cargo", "metadata", "--no-deps", "--format-version", "1"],
                text=True,
            )
        )
        workspace_names = {pkg["name"] for pkg in meta["packages"]}
        rev_deps: dict[str, set[str]] = {name: set() for name in workspace_names}
        for pkg in meta["packages"]:
            for dep in pkg["dependencies"]:
                if dep["name"] in workspace_names:
                    rev_deps[dep["name"]].add(pkg["name"])
        affected = set(changed_crates) & workspace_names
        stack = list(affected)
        while stack:
            cur = stack.pop()
            for dep in rev_deps.get(cur, ()):
                if dep not in affected:
                    affected.add(dep)
                    stack.append(dep)
        affected -= excluded_crates
        if affected:
            pkg_args: list[str] = []
            for name in sorted(affected):
                pkg_args.extend(["-p", name])
            label = f"rust ({','.join(sorted(affected))})"
            script = (
                "set -euo pipefail\n"
                "cargo fmt --check\n"
                f"cargo clippy {' '.join(pkg_args)} --all-targets -- -D warnings\n"
                f"cargo nextest run {' '.join(pkg_args)}\n"
            )
            tasks.append((label, ["bash", "-c", script]))

    if run_full_python:
        tasks.append(("python (full)", ["just", "verify-python"]))
    elif changed_py_tests:
        quoted_tests = shlex.join(changed_py_tests)
        headless_tests = [
            p for p in changed_py_tests if p != "scripts/test_browser_control_acceptance.py"
        ]
        pytest_cmd = (
            f"uv run --no-sync pytest -n auto --dist worksteal {shlex.join(headless_tests)}"
            if headless_tests
            else "true"
        )
        script = (
            "set -euo pipefail\n"
            "if [ -n \"${UV_LOCKED:-}\" ]; then uv run true; else uv run --frozen true; fi\n"
            f"uv run --no-sync ruff format --check {quoted_tests}\n"
            f"uv run --no-sync ruff check {quoted_tests}\n"
            "uv run --no-sync ty check scripts\n"
            f"{pytest_cmd}\n"
        )
        tasks.append((f"python ({len(changed_py_tests)} test file(s))", ["bash", "-c", script]))

    if run_full_js:
        tasks.append(("js (full)", ["just", "verify-js"]))
    else:
        if js_sdk_changed:
            tasks.append((
                "js (sky-cua-js)",
                [
                    "bash",
                    "-c",
                    "set -euo pipefail; cd packages/sky-cua-js; bun install --frozen-lockfile; bun run build; bun run typecheck & p1=$!; bun test test & p2=$!; rc=0; wait $p1 || rc=1; wait $p2 || rc=1; exit $rc",
                ],
            ))
        if js_runtime_changed:
            tasks.append((
                "js (cua-node)",
                [
                    "bash",
                    "-c",
                    "set -euo pipefail; cd runtime/cua-node; bun install --frozen-lockfile; bun run build; bun run typecheck & p1=$!; bun test ./contracts ./production ./compliance & p2=$!; bun test ./test & p3=$!; rc=0; wait $p1 || rc=1; wait $p2 || rc=1; wait $p3 || rc=1; exit $rc",
                ],
            ))

    if run_kotlin:
        tasks.append(("kotlin", ["just", "verify-kotlin"]))

    if not tasks:
        print("verify-changed: no verification lanes affected by changed files")
        raise SystemExit(0)

    print("verify-changed lanes: " + ", ".join(name for name, _ in tasks))

    def run_task(item: tuple[str, list[str]]) -> tuple[str, int, float, str]:
        name, cmd = item
        t0 = time.monotonic()
        res = subprocess.run(cmd, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        return name, res.returncode, time.monotonic() - t0, res.stdout

    t_all = time.monotonic()
    results: list[tuple[str, int, float, str]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(tasks)) as pool:
        results = list(pool.map(run_task, tasks))

    total = time.monotonic() - t_all
    print(f"=== verify-changed summary (wall: {total:.1f}s) ===")
    failed = False
    for name, rc, elapsed, _ in results:
        tag = "PASS" if rc == 0 else f"FAIL (exit {rc})"
        print(f"  [{tag} {elapsed:5.1f}s] {name}")
        if rc != 0:
            failed = True
    if failed:
        for name, rc, _, out in results:
            if rc != 0:
                print(f"\n=== {name} output (exit {rc}) ===\n{out}")
        raise SystemExit(1)
    PY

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

verify-rust-fmt:
    cargo fmt --check

verify-rust-clippy-linux:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
        export RUSTC_WRAPPER=sccache
    fi
    cargo clippy --workspace --all-targets -- -D warnings
    cargo tree --workspace --locked --offline --edges features --invert atspi-connection --depth 5 | awk '
        /atspi-connection feature "(default|p2p)"/ { print; forbidden=1 }
        /atspi-connection feature "wrappers"/ { found=1 }
        END { exit forbidden || !found }
    '

verify-rust-test-linux:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
        export RUSTC_WRAPPER=sccache
    fi
    cargo nextest run --workspace

verify-rust-clippy-macos:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
        export RUSTC_WRAPPER=sccache
    fi
    cargo clippy {{ macos_rust_packages }} --all-targets -- -D warnings

verify-rust-test-macos:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
        export RUSTC_WRAPPER=sccache
    fi
    cargo nextest run {{ macos_rust_packages }}

verify-rust-clippy-windows:
    cargo clippy {{ windows_rust_packages }} --all-targets -- -D warnings

verify-rust-test-windows:
    cargo nextest run {{ windows_rust_packages }}

verify-rust-linux:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
        export RUSTC_WRAPPER=sccache
    fi
    cargo fmt --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo tree --workspace --locked --offline --edges features --invert atspi-connection --depth 5 | awk '
        /atspi-connection feature "(default|p2p)"/ { print; forbidden=1 }
        /atspi-connection feature "wrappers"/ { found=1 }
        END { exit forbidden || !found }
    '
    cargo nextest run --workspace

# rustfmt needs no system libraries, so formatting still covers every crate.
verify-rust-macos:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${RUSTC_WRAPPER:-}" ] && command -v sccache >/dev/null 2>&1; then
        export RUSTC_WRAPPER=sccache
    fi
    cargo fmt --check
    cargo clippy {{ macos_rust_packages }} --all-targets -- -D warnings
    cargo nextest run {{ macos_rust_packages }}

verify-rust-windows:
    cargo fmt --check
    cargo clippy {{ windows_rust_packages }} --all-targets -- -D warnings
    cargo nextest run {{ windows_rust_packages }}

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

# Browser tests import the runtime, and runtime tests read the built browser client.
verify-js:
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

            const procs = buckets.map((bucket) =>
                Bun.spawn(["bun", "test", ...bucket], { stdout: "pipe", stderr: "pipe" })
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

    (
        cd packages/browser-use
        bun run typecheck & types=$!
        bun run test & tests=$!
        wait_all "$types" "$tests"
    ) & browser=$!
    (
        cd packages/sky-cua-js
        bun run build
        bun run typecheck & types=$!
        bun test test & tests=$!
        wait_all "$types" "$tests"
    ) & sdk=$!
    (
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
    ) & runtime=$!
    wait_all "$browser" "$sdk" "$runtime"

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
