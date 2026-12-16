release: verify
  python3 install.py release --patch
  python3 install.py install

# Fast headless verification: Rust + Python + JS. Kotlin runs when a JDK is available.
verify: verify-rust verify-python verify-js verify-kotlin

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

verify-rust-linux:
    #!/usr/bin/env bash
    set -euo pipefail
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
    cargo fmt --check
    cargo clippy {{ macos_rust_packages }} --all-targets -- -D warnings
    cargo nextest run {{ macos_rust_packages }}

verify-rust-windows:
    cargo fmt --check
    cargo clippy {{ windows_rust_packages }} --all-targets -- -D warnings
    cargo nextest run {{ windows_rust_packages }}

verify-python:
    uv run ruff format --check scripts
    uv run ruff check scripts
    uv run basedpyright
    uv run pytest -n auto --dist worksteal --ignore=scripts/test_browser_control_acceptance.py

verify-python-full:
    uv run ruff format --check scripts
    uv run ruff check scripts
    uv run basedpyright
    uv run pytest -n auto --dist worksteal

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

    installs=()
    for dir in packages/browser-use packages/sky-cua-js runtime/cua-node; do
        (cd "$dir" && bun install --frozen-lockfile) &
        installs+=("$!")
    done
    wait_all "${installs[@]}"
    (cd packages/browser-use && bun run build)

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
        for suite in contracts test production compliance; do
            bun test "./$suite" &
            jobs+=("$!")
        done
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
verify-macos-smokes suite="all":
    MACOS_QA_SUITE={{quote(suite)}} ~/.agents/skills/sky-box/scripts/sky-box test -- {{quote(suite)}}
