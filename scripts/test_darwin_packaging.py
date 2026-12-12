"""Desktop-only Apple Silicon packaging, exercised without a macOS host."""

from __future__ import annotations

import json
import os
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
from collections.abc import Sequence
from pathlib import Path

import pytest

import _plugin_bundle as bundle
import build_plugin
import install_mcp_server
import install_plugin
import package_runtime_artifact
import standalone_release as standalone

DARWIN = "darwin-arm64"
NAMES = ("sky-cua-client", "sky-cua-service", "sky-cua-overlay-host")


@pytest.mark.parametrize(
    ("system", "machine", "expected"),
    [
        ("linux", "x86_64", "linux-x64"),
        ("linux", "aarch64", "linux-arm64"),
        ("win32", "AMD64", "windows-x64"),
        ("darwin", "arm64", DARWIN),
        ("darwin", "aarch64", DARWIN),
        ("darwin", "x86_64", None),
        ("win32", "arm64", None),
        ("linux", "riscv64", None),
        ("freebsd", "amd64", None),
    ],
)
def test_platform(
    monkeypatch: pytest.MonkeyPatch, system: str, machine: str, expected: str | None
) -> None:
    monkeypatch.setattr(sys, "platform", system)
    monkeypatch.setattr(bundle.platform, "machine", lambda: machine)
    if expected is None:
        with pytest.raises(RuntimeError, match=f"{system}/{machine}"):
            bundle.current_runtime_platform()
    else:
        assert bundle.current_runtime_platform() == expected


@pytest.mark.skipif(os.name == "nt", reason="POSIX entrypoints")
@pytest.mark.parametrize("name", NAMES)
@pytest.mark.parametrize(
    ("system", "machine", "platform_id"),
    [
        ("Darwin", "arm64", DARWIN),
        ("Linux", "amd64", "linux-x64"),
        ("Linux", "aarch64", "linux-arm64"),
        ("Darwin", "x86_64", None),
    ],
)
def test_wrapper(
    tmp_path: Path, name: str, system: str, machine: str, platform_id: str | None
) -> None:
    root = tmp_path / "plugin root"
    wrapper = root / "bin" / name
    wrapper.parent.mkdir(parents=True)
    shutil.copy2(bundle.REPO_ROOT / "bin" / name, wrapper)
    link = tmp_path / "launcher"
    link.symlink_to(wrapper.relative_to(tmp_path))
    uname = tmp_path / "uname"
    uname.write_text(f'#!/bin/sh\ncase "$1" in -m) echo {machine};; -s) echo {system};; esac\n')
    uname.chmod(0o755)
    env = {"PATH": f"{tmp_path}:/usr/bin:/bin"}
    fallback = root / "target/release" / name
    fallback.parent.mkdir(parents=True)
    fallback.write_text("#!/bin/sh\necho stale\n")
    fallback.chmod(0o755)
    missing = subprocess.run([link], env=env, capture_output=True, text=True)
    assert missing.returncode == 127
    if not platform_id:
        assert f"{system}/{machine}" in missing.stderr
        return
    assert platform_id in missing.stderr
    runtime = wrapper.parent / "runtimes" / platform_id / name
    runtime.parent.mkdir(parents=True)
    runtime.write_text('#!/bin/sh\necho "$0" "$1"\n')
    runtime.chmod(0o755)
    assert subprocess.check_output([link, "a b"], env=env, text=True).strip() == f"{runtime} a b"


@pytest.fixture
def desktop_core(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setattr(sys, "platform", "darwin")
    monkeypatch.setattr(bundle.platform, "machine", lambda: "arm64")
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "target"))
    release = tmp_path / "target/release"
    release.mkdir(parents=True)
    for name in NAMES:
        # Thin arm64 mach_header_64, followed by distinct synthetic bytes.
        (release / name).write_bytes(
            struct.pack("<8I", 0xFEEDFACF, 0x0100000C, 0, 2, 0, 0, 0, 0) + name.encode()
        )
    core = tmp_path / "plugin"
    build_plugin.stage_bundle(core)
    return core


def test_desktop_build_and_reinstall(desktop_core: Path, tmp_path: Path) -> None:
    assert bundle.runtime_binary_names() == list(NAMES)
    assert bundle.chrome_extension_host_path(DARWIN) is None
    assert not (desktop_core / "resources/plugins/openai-bundled").exists()
    assert not (desktop_core / "resources/chrome-extension").exists()
    assert {path.name for path in (desktop_core / "bin").iterdir()} == {"runtimes", *NAMES}
    assert {p.name for p in (desktop_core / "bin/runtimes" / DARWIN).iterdir()} == set(NAMES)

    def plugin_only(command: Sequence[str]) -> None:
        assert Path(command[1]).name == "build_plugin.py"
        assert "--portable-x86-64-v3" not in command
        shutil.copytree(desktop_core, command[command.index("--dist-root") + 1])

    payload, archive = standalone.build_payload(
        tmp_path / "dist",
        create_archive=True,
        portable_x86_64_v3=True,
        runner=plugin_only,
        stage_companion=lambda: pytest.fail("unexpected Android build"),
    )
    assert archive and archive.name == "sky-cua-darwin-arm64.tar.gz"
    with tarfile.open(archive) as tar:
        tar.extractall(tmp_path / "extracted", filter="data")
    extracted = tmp_path / "extracted" / payload.name
    manifest = json.loads((extracted / "RELEASE.json").read_text())
    assert manifest["target"] == DARWIN
    assert set(manifest["paths"].values()) == {"skills", *(f"bin/{name}" for name in NAMES)}
    assert not (extracted / "bin/node").exists()
    assert not (extracted / "browser").exists()
    home = tmp_path / "home"
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "data")}
    installed = home / ".local/share/sky-cua"
    service_path = bundle.runtime_binary_path(DARWIN, "sky-cua-service")
    os.utime(extracted / service_path, (1, 1))
    for attempt in range(2):
        report = standalone.install_payload(extracted, home=home, env=env)
        assert report["launchers"] == [str(home / ".local/bin" / name) for name in NAMES]
        for name in NAMES:
            assert (home / ".local/bin" / name).resolve() == (installed / "bin" / name).resolve()
            relative = bundle.runtime_binary_path(DARWIN, name)
            assert (installed / relative).read_bytes() == (desktop_core / relative).read_bytes()
            assert (installed / relative).stat().st_mode & stat.S_IXUSR
        service = installed / service_path
        assert service.stat().st_mtime_ns > 1_000_000_000
        if attempt == 0:
            service.write_bytes(b"old service")
    assert not (home / ".config").exists()


@pytest.mark.parametrize("damage", ["missing", "linux", "intel", "swapped", "target", "wrapper"])
def test_failed_upgrade_keeps_installed_runtime(
    desktop_core: Path, tmp_path: Path, damage: str
) -> None:
    payload = tmp_path / "payload"
    standalone.assemble_payload(payload, core_root=desktop_core)
    home = tmp_path / "home"
    standalone.install_payload(payload, home=home, env={})
    relative = bundle.runtime_binary_path(DARWIN, "sky-cua-service")
    service = payload / relative
    original = service.read_bytes()
    if damage == "missing":
        service.unlink()
    elif damage == "linux":
        service.write_bytes(b"\x7fELF" + original[4:])
    elif damage == "intel":
        service.write_bytes(original[:4] + struct.pack("<I", 0x01000007) + original[8:])
    elif damage == "swapped":
        shutil.copy2(service.with_name("sky-cua-client"), service)
    elif damage == "target":
        path = payload / "RELEASE.json"
        path.write_text(path.read_text().replace(DARWIN, "linux-x64-glibc"))
    else:
        (payload / "bin/sky-cua-client").chmod(0o644)
    with pytest.raises((FileNotFoundError, ValueError), match=r"sky-cua|darwin-arm64"):
        standalone.install_payload(payload, home=home, env={})
    assert (home / ".local/share/sky-cua" / relative).read_bytes() == original


def test_plugin_and_mcp_preflight_before_replace(desktop_core: Path, tmp_path: Path) -> None:
    plugin, mcp = tmp_path / "installed", tmp_path / "mcp"
    install_plugin.install_bundle(desktop_core, plugin, symlink=False)
    client = install_mcp_server.install_bundle_binaries(desktop_core, mcp)
    assert client == mcp / "bin/sky-cua-client"
    runtime = Path("bin/runtimes") / DARWIN
    for name in NAMES:
        assert (plugin / runtime / name).read_bytes() == (mcp / "bin" / name).read_bytes()
    (desktop_core / runtime / "sky-cua-client").write_bytes(b"bad")
    with pytest.raises(ValueError, match="Mach-O"):
        install_plugin.install_bundle(desktop_core, plugin, symlink=False)
    (desktop_core / runtime / "sky-cua-client").write_bytes(
        (plugin / runtime / "sky-cua-service").read_bytes()
    )
    (desktop_core / runtime / "sky-cua-overlay-host").unlink()
    with pytest.raises(FileNotFoundError, match="overlay-host"):
        install_plugin.install_bundle(desktop_core, plugin, symlink=False)
    with pytest.raises(FileNotFoundError, match="overlay-host"):
        install_mcp_server.install_bundle_binaries(desktop_core, mcp)
    assert client.read_bytes() == (plugin / runtime / "sky-cua-client").read_bytes()
    assert client.read_bytes().endswith(b"sky-cua-client")


def test_optional_darwin_artifact_merges_as_a_complete_set(
    desktop_core: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(package_runtime_artifact, "REPO_ROOT", tmp_path)
    artifacts = tmp_path / "artifacts"
    staged = package_runtime_artifact.package_runtime_artifact(DARWIN, artifacts)
    for platform_id in bundle.REQUIRED_RUNTIME_PLATFORMS:
        (artifacts / platform_id).mkdir()
        for relative in bundle.platform_runtime_binary_paths(platform_id):
            (artifacts / platform_id / relative.name).write_text("foreign")
    merged = tmp_path / "merged"
    bundle.merge_runtime_artifacts(merged, artifacts)
    for relative in bundle.platform_runtime_binary_paths(DARWIN):
        assert (merged / relative).read_bytes() == (desktop_core / relative).read_bytes()
    (staged / "sky-cua-service").unlink()
    with pytest.raises(FileNotFoundError, match="sky-cua-service"):
        bundle.merge_runtime_artifacts(merged, artifacts)
