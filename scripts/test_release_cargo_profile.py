"""Release builds must not inherit developer Cargo profile or CPU settings."""

from __future__ import annotations

import shlex
import shutil
import tomllib
from pathlib import Path

import pytest

import build_plugin

REPO_ROOT = Path(__file__).resolve().parents[1]
HOSTILE_CARGO_CONFIG = """\
[profile.release]
panic = "abort"
debug = false
strip = "symbols"
codegen-units = 1
lto = "off"
opt-level = 0

[target.aarch64-apple-darwin]
rustflags = ["-Ctarget-cpu=native"]

[build]
rustflags = ["-Ctarget-cpu=native"]
"""


def test_repository_cargo_config_and_build_overrides_pin_release_profile() -> None:
    manifest = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    config = tomllib.loads((REPO_ROOT / ".cargo/config.toml").read_text(encoding="utf-8"))
    release = manifest["profile"]["release"]

    assert release == {
        "opt-level": 3,
        "lto": "thin",
        "codegen-units": 16,
        "panic": "unwind",
        "debug": 1,
        "strip": "none",
    }
    assert config["profile"]["release"] == release
    overrides = {
        key.removeprefix("profile.release."): tomllib.loads(f"value = {value}")["value"]
        for key, value in build_plugin.RELEASE_PROFILE_OVERRIDES
    }
    assert overrides == release


def test_darwin_release_env_and_command_pin_baseline_cpu(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("RUSTFLAGS", "-Ctarget-cpu=native")
    monkeypatch.setenv("CARGO_ENCODED_RUSTFLAGS", "-Ctarget-cpu=native")
    monkeypatch.setenv("CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS", "-Ctarget-cpu=native")

    env = build_plugin.release_cargo_env("darwin-arm64")

    assert env["RUSTFLAGS"] == "-Ctarget-cpu=apple-m1"
    assert "CARGO_ENCODED_RUSTFLAGS" not in env
    command = build_plugin.cargo_build_command("darwin-arm64")
    assert build_plugin.DARWIN_RUSTFLAGS_CONFIG in command
    for key, value in build_plugin.RELEASE_PROFILE_OVERRIDES:
        assert f"{key}={value}" in command

    monkeypatch.delenv("RUSTFLAGS")
    assert "RUSTFLAGS" not in build_plugin.release_cargo_env("linux-x64")


def rustc_invocation_arguments(stderr: str) -> list[str]:
    for line in stderr.splitlines():
        if "Running `" in line and "--crate-name probe" in line:
            command = shlex.split(line.split("Running `", 1)[1].rsplit("`", 1)[0])
            for index, token in enumerate(command):
                if token == "rustc" or token.endswith("/rustc"):
                    return command[index + 1 :]
    raise AssertionError(f"no rustc invocation found in cargo output:\n{stderr}")


def rustc_codegen_options(arguments: list[str]) -> dict[str, str]:
    options: dict[str, str] = {}
    index = 0
    while index < len(arguments):
        token = arguments[index]
        if token == "-C" and index + 1 < len(arguments):
            option = arguments[index + 1]
            index += 2
        elif token.startswith("-C") and len(token) > 2:
            option = token[2:]
            index += 1
        else:
            index += 1
            continue
        key, _, value = option.partition("=")
        options[key] = value
    return options


@pytest.mark.skipif(shutil.which("cargo") is None, reason="cargo is not installed")
def test_release_build_ignores_hostile_cargo_config(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    platform_id = build_plugin.current_runtime_platform()
    crate = tmp_path / "probe"
    (crate / "src").mkdir(parents=True)
    (crate / ".cargo").mkdir()
    (crate / "Cargo.toml").write_text(
        '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2024"\n',
        encoding="utf-8",
    )
    (crate / "src/main.rs").write_text("fn main() {}\n", encoding="utf-8")
    shutil.copy2(REPO_ROOT / ".cargo/config.toml", crate / ".cargo/config.toml")
    cargo_home = tmp_path / "cargo-home"
    cargo_home.mkdir()
    (cargo_home / "config.toml").write_text(HOSTILE_CARGO_CONFIG, encoding="utf-8")

    monkeypatch.setenv("CARGO_HOME", str(cargo_home))
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "target"))
    monkeypatch.setenv("CARGO_PROFILE_RELEASE_PANIC", "abort")
    monkeypatch.setenv("CARGO_PROFILE_RELEASE_DEBUG", "false")
    monkeypatch.setenv("CARGO_PROFILE_RELEASE_STRIP", "symbols")
    monkeypatch.setenv("CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS", "-Ctarget-cpu=native")
    monkeypatch.setenv("RUSTFLAGS", "-Ctarget-cpu=native")
    monkeypatch.setenv("CARGO_ENCODED_RUSTFLAGS", "-Ctarget-cpu=native")
    monkeypatch.delenv("RUSTC_WRAPPER", raising=False)
    monkeypatch.delenv("RUSTC_WORKSPACE_WRAPPER", raising=False)

    command = build_plugin.cargo_build_command(platform_id)
    package_index = command.index("--package")
    command = [*command[:package_index], "-vv"]
    monkeypatch.setattr(build_plugin, "REPO_ROOT", crate)
    monkeypatch.setattr(build_plugin, "CARGO_BUILD_COMMAND", command)
    result = build_plugin.run_cargo_build()

    assert result.returncode == 0, result.stderr
    options = rustc_codegen_options(rustc_invocation_arguments(result.stderr))
    assert options["opt-level"] == "3"
    assert options["lto"] == "thin"
    assert options["codegen-units"] == "16"
    assert options.get("panic") in (None, "unwind")
    assert options["debuginfo"] == "1"
    assert options.get("strip") in (None, "none")
    if platform_id == build_plugin.DARWIN_ARM64:
        assert options["target-cpu"] == "apple-m1"
