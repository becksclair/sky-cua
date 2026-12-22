"""Cross-check checkout entrypoints and the documentation tree used by CI."""

import json
import os
import re
import subprocess
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def test_stdio_entrypoint_launches_the_executable_directly() -> None:
    server = json.loads((ROOT / ".mcp.json").read_text())["mcpServers"]["computer-use"]
    assert server["cwd"] == "."
    assert (server["command"], server["args"]) == ("./bin/sky-cua-client", ["mcp"])
    for name in (
        "sky-cua-client",
        "sky-cua-service",
        "sky-cua-overlay-host",
        "sky-cua-browser-preflight",
    ):
        wrapper = ROOT / "bin" / name
        assert wrapper.is_file() and os.access(wrapper, os.X_OK), wrapper


def test_doc_layout() -> None:
    for folder in ("goals", "specs", "prds", "rfcs", "archive/plans"):
        assert not (ROOT / folder).exists(), folder
    for directory in ("docs/features", "docs/runtime", "docs/operations", "docs/research", "plans"):
        for path in (ROOT / directory).glob("*.md"):
            if path.name == "AGENTS.md":
                continue
            prefix = r"\d{4}-(?:0[1-9]|1[0-2])-" if directory == "docs/research" else ""
            assert re.fullmatch(prefix + r"[a-z][a-z0-9_-]*\.md", path.name), path
            if directory == "docs/features":
                assert not re.search(
                    r"^## (?:Progress|Surprises & Discoveries|Decision Log)\s*$",
                    path.read_text(),
                    re.MULTILINE | re.IGNORECASE,
                ), path


def test_rust_test_commands_use_process_isolation() -> None:
    for path in [
        ROOT / "justfile",
        ROOT / "README.md",
        *(ROOT / "scripts").rglob("*.sh"),
        *(ROOT / "docs/runtime").glob("*.md"),
        *(ROOT / "plans").glob("*.md"),
        *(ROOT / ".github/workflows").glob("*.yml"),
        *(ROOT / "docs/features").glob("*.md"),
        *(ROOT / "docs/operations").glob("*.md"),
    ]:
        for line in path.read_text().splitlines():
            if re.search(r"(?:^|&&|run:)\s*cargo\s+(?:\+\S+\s+)?test\b", line):
                assert "--doc" in line, (path, line)


def test_every_build_uses_the_same_bun() -> None:
    """Another Bun packs other bytes, which then fail the locked hash of the sky-cua package."""
    pinned = tomllib.loads((ROOT / "mise.toml").read_text())["tools"]["bun"]
    text = "".join(path.read_text() for path in (ROOT / ".github/workflows").glob("*.yml"))
    assert set(re.findall(r"bun-version: *(\S+)", text)) == {pinned}


def test_verification_preserves_type_checks_and_workspace_coverage() -> None:
    config = tomllib.loads((ROOT / "pyproject.toml").read_text())["tool"]["ty"]
    assert "scripts" in config["src"]["include"]
    rules = config.get("rules", {})
    for core_rule in ("invalid-argument-type", "invalid-assignment", "import-not-found"):
        assert rules.get(core_rule) != "ignore", core_rule

    for target in ("linux", "macos", "windows"):
        run = subprocess.run(
            ["just", "--dry-run", f"verify-rust-{target}"],
            cwd=ROOT,
            check=True,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        commands = [line.split() for line in run.stdout.splitlines()]
        nextest = [cmd for cmd in commands if cmd[:3] == ["cargo", "nextest", "run"]]
        assert len(nextest) == 1 and "--workspace" in nextest[0], run.stdout
        if target == "linux":
            assert "--exclude" not in nextest[0]
        if target == "windows":
            clippy = [cmd for cmd in commands if cmd[:2] == ["cargo", "clippy"]]
            assert len(clippy) == 1
            for command in (clippy[0], nextest[0]):
                assert "--workspace" in command
                assert {command[i + 1] for i, arg in enumerate(command) if arg == "--exclude"} == {
                    "sky-cua-linux",
                    "sky-cua-cosmic-helper",
                    "sky-cua-input-helper",
                }
