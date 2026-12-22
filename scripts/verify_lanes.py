#!/usr/bin/env python3
"""Choose the verification lanes that a change can affect.

`ci` prints them for .github/workflows/ci.yml. `changed BASE` runs them for `just verify-changed`,
narrowed to the affected crates, test files and packages. `all` runs them for `just verify`.
All read the table below. A path that it does not know runs every lane.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
import time
from collections.abc import Iterable
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[1]

# A trailing "/" covers a folder and a leading "*" an ending. Any other entry is one file.
# These decide what each lane runs.
SHARED = ("justfile", "scripts/verify_lanes.py", ".github/workflows/ci.yml")
# The tests that read each path. The runtime tests also read the build of Browser Use,
# and a Browser Use test runs the plugin that these scripts stage.
JS_READERS = {
    "packages/sky-cua-js/": ("packages/sky-cua-js",),
    "runtime/cua-node/": ("packages/browser-use", "runtime/cua-node"),
    "scripts/build_plugin.py": ("packages/browser-use",),
    "scripts/_plugin_bundle.py": ("packages/browser-use",),
    "scripts/_portable_elf.py": ("packages/browser-use",),
    "scripts/deploy_freshness.py": ("packages/browser-use",),
}
LANES = {
    # A change outside crates/ runs the whole workspace.
    "rust": (
        *SHARED,
        "docs/runtime/fixtures/phone-control-v2/",
        "packages/browser-use/fixtures/",
        "resources/",
        "bin/sky-cua-client",
        "Cargo.toml",
        "Cargo.lock",
        ".cargo/",
        "rust-toolchain.toml",
        ".config/nextest.toml",
        "scripts/ci_workspace_build.py",
        ".github/workflows/rust.yml",
        "crates/",
    ),
    # Contract tests read most of the tree: model docs, plugin and standalone packaging,
    # env-key parity, workspace dependencies, overlay fixtures and agent guides.
    "python": (
        *SHARED,
        "scripts/",
        "pyproject.toml",
        "uv.lock",
        "install.py",
        "packages/",
        "runtime/",
        "skills/",
        "resources/",
        "opencode/.mcp.json",
        "opencode/resources/app-instructions/",
        "goals/",
        "specs/",
        "prds/",
        "rfcs/",
        "archive/plans/",
        "assets/",
        "bin/",
        "android/phone-companion/app/src/main/java/com/skycua/phonecompanion/",
        "*.kts",
        "docs/",
        "plans/",
        ".agents/",
        ".config/",
        ".github/workflows/",
        ".mcp.json",
        ".sky-box.toml",
        ".codex-plugin/",
        ".claude-plugin/",
        "Cargo.toml",
        "Cargo.lock",
        ".cargo/",
        "crates/",
        "mise.toml",
        "*.md",
    ),
    "js": (
        *SHARED,
        *JS_READERS,
        "packages/",
        "resources/",
        "crates/sky-cua-platform/tests/fixtures/service-protocol-cua-js.json",
        ".github/workflows/js.yml",
        "mise.toml",
    ),
    # GitHub runs no Kotlin lane. `just verify` and `just verify-changed` do.
    "kotlin": (
        *SHARED,
        "android/",
        "docs/runtime/fixtures/",
        "resources/overlay/",
        "mise.toml",
    ),
}
CI_LANES = ("rust", "python", "js")
# Tracked paths that no lane reads.
UNREAD = (
    ".claude/",
    ".clawpatch/",
    ".codex/",
    ".github/dependabot.yml",
    ".gitignore",
    "docker/",
    "opencode.jsonc",
    "opencode/",
)

# GStreamer, Wayland and evdev need Linux libraries.
EXCLUDED_CRATES = {
    "darwin": {"sky-cua-linux", "sky-cua-cosmic-helper"},
    "windows": {"sky-cua-linux", "sky-cua-cosmic-helper", "sky-cua-input-helper"},
}


class Task(NamedTuple):
    name: str
    command: list[str]


WHOLE = [Task(f"{lane} (full)", ["just", f"verify-{lane}"]) for lane in LANES]


def matches(path: str, patterns: Iterable[str]) -> bool:
    return any(
        path.endswith(pattern[1:])
        if pattern.startswith("*")
        else path.startswith(pattern)
        if pattern.endswith("/")
        else path == pattern
        for pattern in patterns
    )


def lanes_of(path: str) -> set[str] | None:
    """The lanes that read this path, or None for a path that the table does not know."""
    lanes = {lane for lane, patterns in LANES.items() if matches(path, patterns)}
    return lanes if lanes or matches(path, UNREAD) else None


def lanes_for(paths: Iterable[str] | None) -> set[str]:
    """The lanes these paths can affect. An unknown change (None) or path affects all."""
    chosen: set[str] = set()
    for lanes in [None] if paths is None else map(lanes_of, paths):
        if lanes is None:
            return set(LANES)
        chosen |= lanes
    return chosen


def git(*args: str, root: Path = ROOT) -> str:
    return subprocess.run(
        ["git", *args], cwd=root, check=True, stdout=subprocess.PIPE, text=True
    ).stdout


def git_paths(*args: str, root: Path = ROOT) -> set[str]:
    return set(filter(None, git(*args, root=root).split("\0")))


def ci_changes(event: str, before: str, root: Path = ROOT) -> set[str] | None:
    """What a run tests beyond the last tested commit, or None if that is unknown."""
    if event == "pull_request":
        # A pull request checks out its merge commit, whose first parent is main.
        base = "HEAD^1"
    elif event == "push" and before:
        base = before
    else:
        return None
    try:
        if event == "push":
            # A new or rewritten branch has no usable base.
            git("fetch", "--quiet", "--depth=1", "origin", base, root=root)
        return git_paths("diff", "--name-only", "--no-renames", "-z", base, "HEAD", root=root)
    except subprocess.CalledProcessError:
        return None


def local_changes(base: str, root: Path = ROOT) -> set[str]:
    merge_base = git("merge-base", base, "HEAD", root=root).strip()
    return git_paths(
        "diff", "--name-only", "--no-renames", "-z", merge_base, root=root
    ) | git_paths("ls-files", "--others", "--exclude-standard", "-z", root=root)


def dependents(changed: set[str], metadata: dict) -> set[str]:
    """The changed crates and all that use them."""
    users: dict[str, set[str]] = {package["name"]: set() for package in metadata["packages"]}
    for package in metadata["packages"]:
        for dependency in package["dependencies"]:
            if dependency["name"] in users:
                users[dependency["name"]].add(package["name"])
    affected, pending = set(), sorted(changed)
    while pending:
        crate = pending.pop()
        if crate not in affected:
            affected.add(crate)
            pending += users[crate]
    return affected


def script(name: str, *lines: str) -> Task:
    return Task(name, ["bash", "-c", "\n".join(("set -euo pipefail", *lines))])


def rust_task(paths: set[str], system: str) -> Task | None:
    """Tests of the changed crates and their dependents, or None for the whole workspace."""
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=ROOT, text=True
        )
    )
    changed = {Path(path).parts[1] for path in paths}
    if not changed <= {package["name"] for package in metadata["packages"]}:
        return None  # A crate was removed or renamed.
    affected = sorted(dependents(changed, metadata) - EXCLUDED_CRATES.get(system, set()))
    if not affected:
        return Task("rust (no crate builds here)", ["just", "verify-rust-fmt"])
    selected = " ".join(f"-p {name}" for name in affected)
    return script(
        f"rust ({','.join(affected)})",
        "cargo fmt --check",
        f"cargo clippy {selected} --all-targets -- -D warnings",
        f"cargo nextest run {selected}",
    )


def python_task(paths: set[str]) -> Task | None:
    """Only the changed test files, or None if other tests may read the change."""
    if not all(
        path.startswith("scripts/") and Path(path).match("test_*.py") and (ROOT / path).exists()
        for path in paths
    ):
        return None
    # Some test files provide fixtures to others.
    names = "|".join(Path(path).stem for path in paths)
    imports = re.compile(rf"^\s*(?:from|import) (?:{names})\b", re.MULTILINE)
    if any(imports.search(file.read_text()) for file in (ROOT / "scripts").rglob("*.py")):
        return None
    tests = shlex.join(sorted(paths))
    # This one needs a desktop. `just verify-python-full` runs it.
    headless = shlex.join(sorted(paths - {"scripts/test_browser_control_acceptance.py"}))
    return script(
        f"python ({len(paths)} test files)",
        'if [ -n "${UV_LOCKED:-}" ]; then uv run true; else uv run --frozen true; fi',
        f"uv run --no-sync ruff format --check {tests}",
        f"uv run --no-sync ruff check {tests}",
        "uv run --no-sync ty check scripts",
        f"uv run --no-sync pytest -n auto --dist worksteal {headless}" if headless else "true",
    )


def js_task(paths: set[str]) -> Task | None:
    """Only the packages whose tests read these paths, or None if any of them may."""
    if not all(matches(path, JS_READERS) for path in paths):
        return None
    changed = {folder for folder in JS_READERS for path in paths if path.startswith(folder)}
    packages = sorted({reader for folder in changed for reader in JS_READERS[folder]})
    return Task(f"js ({', '.join(packages)})", ["just", "verify-js", *packages])


def tasks_for(paths: set[str], system: str) -> list[Task]:
    """One task for each affected lane, narrowed when only parts of it can be affected."""
    read = {lane: {path for path in paths if matches(path, LANES[lane])} for lane in LANES}
    chosen = lanes_for(paths)
    narrow: dict[str, Task | None] = {}
    if None not in map(lanes_of, paths):
        if read["rust"] and all(path.startswith("crates/") for path in read["rust"]):
            narrow["rust"] = rust_task(read["rust"], system)
        if read["python"]:
            narrow["python"] = python_task(read["python"])
        if read["js"]:
            narrow["js"] = js_task(read["js"])
    return [
        narrow.get(lane) or whole
        for lane, whole in zip(LANES, WHOLE, strict=True)
        if lane in chosen
    ]


def run(tasks: list[Task]) -> int:
    env = os.environ.copy()
    if not env.get("RUSTC_WRAPPER") and shutil.which("sccache"):
        env["RUSTC_WRAPPER"] = "sccache"
    if any(task.name.startswith(("python", "js")) for task in tasks) and shutil.which("bun"):
        # Both lanes read this build, so neither may make it while the other one runs.
        subprocess.run(["just", "build-browser-use"], cwd=ROOT, check=True)
        env["SKY_CUA_BROWSER_USE_BUILT"] = "1"

    def timed(task: Task) -> tuple[Task, subprocess.CompletedProcess[str], float]:
        started = time.monotonic()
        done = subprocess.run(
            task.command,
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        return task, done, time.monotonic() - started

    started = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(len(tasks)) as pool:
        results = list(pool.map(timed, tasks))
    print(f"=== summary (wall: {time.monotonic() - started:.1f}s) ===")
    for task, done, seconds in results:
        verdict = f"FAIL (exit {done.returncode})" if done.returncode else "PASS"
        print(f"  [{verdict} {seconds:5.1f}s] {task.name}")
    for task, done, _ in results:
        if done.returncode:
            print(f"\n=== {task.name} output (exit {done.returncode}) ===\n{done.stdout}")
    return int(any(done.returncode for _, done, _ in results))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("ci")
    commands.add_parser("all")
    changed = commands.add_parser("changed")
    changed.add_argument("base", nargs="?", default="origin/main")
    args = parser.parse_args(argv)

    if args.command == "ci":
        chosen = lanes_for(ci_changes(os.environ["EVENT"], os.environ.get("BEFORE", "")))
        for lane in CI_LANES:
            print(f"{lane}={str(lane in chosen).lower()}")
        return 0

    if args.command == "all":
        return run(WHOLE)

    try:
        paths = local_changes(args.base)
    except subprocess.CalledProcessError:
        print(f"verify-changed: no common commit with {args.base!r}", file=sys.stderr)
        return 2
    tasks = tasks_for(paths, platform.system().lower())
    names = ", ".join(task.name for task in tasks) or "none"
    print(f"verify-changed: {len(paths)} changed file(s) vs {args.base}, lanes: {names}")
    return run(tasks) if tasks else 0


if __name__ == "__main__":
    sys.exit(main())
