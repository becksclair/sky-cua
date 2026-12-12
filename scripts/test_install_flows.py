"""Tests for plugin and MCP server install flows."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

import _codex_exec
import _install_shared
import _kwin_effect as kwin_effect
import _plugin_bundle as plugin_bundle
import install_mcp_server
import install_plugin
from _plugin_bundle import (
    current_runtime_platform,
    runtime_binary_names,
    runtime_binary_path,
    runtime_binary_source_name,
)
from _test_support import (
    write_minimal_bundle,
)
from deploy_freshness import STAMP_SUFFIX


def _stub_current_unix_user(monkeypatch: pytest.MonkeyPatch, user: str) -> None:
    monkeypatch.setattr(install_mcp_server.os, "getuid", lambda: 1000)
    monkeypatch.setitem(
        sys.modules,
        "pwd",
        SimpleNamespace(getpwuid=lambda _uid: SimpleNamespace(pw_name=user)),
    )


def test_install_bundle_uses_runtime_binary_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(sys, "platform", "linux")
    source = tmp_path / "source"
    destination = tmp_path / "installed"
    write_minimal_bundle(source, binaries=runtime_binary_names())

    install_plugin.install_bundle(source, destination, symlink=False)

    platform_id = current_runtime_platform()
    for binary_name in plugin_bundle.platform_runtime_binary_base_names(platform_id):
        binary_path = destination / runtime_binary_path(platform_id, binary_name)
        assert binary_path.exists()
        if not binary_path.name.endswith(".exe"):
            assert binary_path.stat().st_mode & 0o111


def test_install_plugin_skips_browser_preflight_on_non_linux(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    destination = tmp_path / "installed"
    preflight = destination / "resources" / "chrome_preflight.py"
    preflight.parent.mkdir(parents=True)
    preflight.write_text("raise SystemExit(99)", encoding="utf-8")
    calls: list[list[str]] = []

    def fake_run(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(command)
        return subprocess.CompletedProcess(command, 0)

    monkeypatch.setattr(install_plugin.sys, "platform", "win32")
    monkeypatch.setattr(install_plugin.subprocess, "run", fake_run)

    install_plugin.run_browser_preflight(destination, tmp_path / "codex-home")

    assert calls == []


def test_generic_mcp_install_copies_all_current_platform_binaries(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repo_root = tmp_path / "repo"
    release_root = repo_root / "target" / "release"
    release_root.mkdir(parents=True)
    target_dir = tmp_path / "installed"
    monkeypatch.setattr(sys, "platform", "linux")
    platform_id = install_mcp_server.current_platform()

    for binary_name in install_mcp_server.platform_runtime_binary_base_names(platform_id):
        source_name = runtime_binary_source_name(platform_id, binary_name)
        (release_root / source_name).write_text(binary_name, encoding="utf-8")
    app_index = repo_root / install_mcp_server.APP_INSTRUCTIONS_SUBPATH / "index.json"
    app_index.parent.mkdir(parents=True, exist_ok=True)
    app_index.write_text('{"entries":[]}\n', encoding="utf-8")

    monkeypatch.setattr(_install_shared, "REPO_ROOT", repo_root)

    client_path = install_mcp_server.install_binaries(target_dir)

    assert client_path == target_dir / install_mcp_server.entrypoint_path(
        platform_id, "sky-cua-client"
    )
    assert (target_dir / install_mcp_server.APP_INSTRUCTIONS_SUBPATH / "index.json").exists()
    for binary_name in install_mcp_server.platform_runtime_binary_base_names(platform_id):
        binary_path = target_dir / install_mcp_server.entrypoint_path(platform_id, binary_name)
        assert binary_path.exists()
        if not binary_path.name.endswith(".exe"):
            assert binary_path.stat().st_mode & 0o111


def test_generic_mcp_install_copies_client_build_stamp(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repo_root = tmp_path / "repo"
    release_root = repo_root / "target" / "release"
    release_root.mkdir(parents=True)
    target_dir = tmp_path / "installed"
    monkeypatch.setattr(sys, "platform", "linux")
    platform_id = install_mcp_server.current_platform()

    for binary_name in install_mcp_server.platform_runtime_binary_base_names(platform_id):
        source_name = runtime_binary_source_name(platform_id, binary_name)
        source = release_root / source_name
        source.write_text(binary_name, encoding="utf-8")
        if binary_name == "sky-cua-client":
            source.with_name(source.name + STAMP_SUFFIX).write_text(
                '{"version":1}\n', encoding="utf-8"
            )

    monkeypatch.setattr(_install_shared, "REPO_ROOT", repo_root)

    client_path = install_mcp_server.install_binaries(target_dir)

    assert (
        client_path.with_name(client_path.name + STAMP_SUFFIX).read_text(encoding="utf-8")
        == '{"version":1}\n'
    )


def test_generic_mcp_install_removes_stale_client_build_stamp(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repo_root = tmp_path / "repo"
    release_root = repo_root / "target" / "release"
    release_root.mkdir(parents=True)
    target_dir = tmp_path / "installed"
    monkeypatch.setattr(sys, "platform", "linux")
    platform_id = install_mcp_server.current_platform()
    stale_client = target_dir / install_mcp_server.entrypoint_path(platform_id, "sky-cua-client")
    stale_client.parent.mkdir(parents=True, exist_ok=True)
    stale_client.write_text("old", encoding="utf-8")
    stale_client.with_name(stale_client.name + STAMP_SUFFIX).write_text(
        '{"source_fingerprint":"stale"}\n',
        encoding="utf-8",
    )

    for binary_name in install_mcp_server.platform_runtime_binary_base_names(platform_id):
        source_name = runtime_binary_source_name(platform_id, binary_name)
        (release_root / source_name).write_text(binary_name, encoding="utf-8")

    monkeypatch.setattr(_install_shared, "REPO_ROOT", repo_root)

    client_path = install_mcp_server.install_binaries(target_dir)

    assert not client_path.with_name(client_path.name + STAMP_SUFFIX).exists()


def test_install_app_instructions_co_locates_runtime_resources(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    index = repo / install_mcp_server.APP_INSTRUCTIONS_SUBPATH / "index.json"
    index.parent.mkdir(parents=True, exist_ok=True)
    index.write_text('{"entries": []}\n', encoding="utf-8")

    target_dir = tmp_path / "installed"
    target_dir.mkdir()

    destination = install_mcp_server.install_app_instructions(target_dir, repo)

    assert destination == target_dir / install_mcp_server.APP_INSTRUCTIONS_SUBPATH
    assert destination is not None
    assert (destination / "index.json").read_text(encoding="utf-8") == '{"entries": []}\n'


def test_install_app_instructions_noops_when_source_absent(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    target_dir = tmp_path / "installed"
    target_dir.mkdir()

    destination = install_mcp_server.install_app_instructions(target_dir, repo)

    assert destination is None
    assert not (target_dir / install_mcp_server.APP_INSTRUCTIONS_SUBPATH).exists()


def test_bundle_binary_install_copies_from_bundle_not_release_build(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repo_root = tmp_path / "repo"
    release_root = repo_root / "target" / "release"
    release_root.mkdir(parents=True)
    bundle_root = tmp_path / "bundle"
    target_dir = tmp_path / "installed"
    monkeypatch.setattr(sys, "platform", "linux")
    platform_id = install_mcp_server.current_platform()

    for binary_name in install_mcp_server.platform_runtime_binary_base_names(platform_id):
        source_name = runtime_binary_source_name(platform_id, binary_name)
        (release_root / source_name).write_text(f"release {binary_name}", encoding="utf-8")
        bundle_binary = bundle_root / runtime_binary_path(platform_id, binary_name)
        bundle_binary.parent.mkdir(parents=True, exist_ok=True)
        bundle_binary.write_text(f"bundle {binary_name}", encoding="utf-8")
    bundle_index = bundle_root / install_mcp_server.APP_INSTRUCTIONS_SUBPATH / "index.json"
    bundle_index.parent.mkdir(parents=True, exist_ok=True)
    bundle_index.write_text('{"entries":[]}\n', encoding="utf-8")

    monkeypatch.setattr(_install_shared, "REPO_ROOT", repo_root)

    client_path = install_mcp_server.install_bundle_binaries(bundle_root, target_dir)

    assert client_path == target_dir / install_mcp_server.entrypoint_path(
        platform_id, "sky-cua-client"
    )
    assert (target_dir / install_mcp_server.APP_INSTRUCTIONS_SUBPATH / "index.json").exists()
    for binary_name in install_mcp_server.platform_runtime_binary_base_names(platform_id):
        binary_path = target_dir / install_mcp_server.entrypoint_path(platform_id, binary_name)
        assert binary_path.read_text(encoding="utf-8") == f"bundle {binary_name}"


def test_bundle_binary_install_requires_bundle_binaries(
    tmp_path: Path,
) -> None:
    bundle_root = tmp_path / "bundle"
    bundle_root.mkdir()

    with pytest.raises(FileNotFoundError, match="bundle binary not found"):
        install_mcp_server.install_bundle_binaries(bundle_root, tmp_path / "installed")


def test_generic_mcp_bin_links_use_platform_entrypoint_names(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target_dir = tmp_path / "installed"
    bin_dir = tmp_path / "bin"
    for name in install_mcp_server.platform_runtime_binary_base_names("windows-x64"):
        binary = target_dir / install_mcp_server.entrypoint_path("windows-x64", name)
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_text(name, encoding="utf-8")
    monkeypatch.setattr(install_mcp_server, "current_platform", lambda: "windows-x64")

    install_mcp_server.link_current_platform_binaries(target_dir, bin_dir)

    assert (bin_dir / "sky-cua-client.exe").readlink() == target_dir / "bin" / "sky-cua-client.exe"
    assert (
        bin_dir / "sky-cua-service.exe"
    ).readlink() == target_dir / "bin" / "sky-cua-service.exe"
    assert (bin_dir / "sky-cua-overlay-host.exe").readlink() == (
        target_dir / "bin" / "sky-cua-overlay-host.exe"
    )
    assert not (bin_dir / "sky-cua-client").exists()


def test_generic_mcp_bin_links_copy_when_symlinks_are_unavailable(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target_dir = tmp_path / "installed"
    bin_dir = tmp_path / "bin"
    binary = target_dir / install_mcp_server.entrypoint_path("windows-x64", "sky-cua-client")
    binary.parent.mkdir(parents=True, exist_ok=True)
    binary.write_text("client", encoding="utf-8")
    service = target_dir / install_mcp_server.entrypoint_path("windows-x64", "sky-cua-service")
    service.write_text("service", encoding="utf-8")
    overlay = target_dir / install_mcp_server.entrypoint_path("windows-x64", "sky-cua-overlay-host")
    overlay.write_text("overlay", encoding="utf-8")

    def fake_symlink_to(self: Path, target: Path) -> None:
        _ = self, target
        raise OSError("symlinks unavailable")

    monkeypatch.setattr(install_mcp_server, "current_platform", lambda: "windows-x64")
    monkeypatch.setattr(Path, "symlink_to", fake_symlink_to)

    install_mcp_server.link_current_platform_binaries(target_dir, bin_dir)

    assert (bin_dir / "sky-cua-client.exe").read_text(encoding="utf-8") == "client"
    assert (bin_dir / "sky-cua-service.exe").read_text(encoding="utf-8") == "service"
    assert (bin_dir / "sky-cua-overlay-host.exe").read_text(encoding="utf-8") == "overlay"


def test_install_mcp_server_has_no_top_level_pwd_import() -> None:
    source = Path(install_mcp_server.__file__).read_text(encoding="utf-8")

    assert "\nimport pwd\n" not in source


def test_generic_mcp_restart_runtime_stops_installed_processes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    calls: list[tuple[list[Path], bool]] = []
    atspi_refreshes = 0

    def fake_stop_unix_runtime_processes(
        search_roots: list[Path], *, match_all_paths: bool = False
    ) -> None:
        calls.append((search_roots, match_all_paths))

    def fake_refresh_accessibility_bus() -> None:
        nonlocal atspi_refreshes
        atspi_refreshes += 1

    monkeypatch.setattr(
        install_mcp_server,
        "refresh_accessibility_bus",
        fake_refresh_accessibility_bus,
    )
    monkeypatch.setattr(
        install_mcp_server,
        "stop_unix_runtime_processes",
        fake_stop_unix_runtime_processes,
    )
    monkeypatch.setattr(install_mcp_server, "stop_windows_cache_processes", lambda _root: None)

    install_mcp_server.restart_runtime_processes(target_dir)

    # The AT-SPI registry reset is opt-in: a plain restart must not wipe running
    # apps' accessibility registrations.
    assert atspi_refreshes == 0
    assert calls == [([target_dir], False)]

    install_mcp_server.restart_runtime_processes(target_dir, refresh_accessibility=True)

    # Explicitly requested, the reset runs.
    assert atspi_refreshes == 1
    assert calls == [([target_dir], False), ([target_dir], False)]

    # reap_all reaps the whole stack regardless of path.
    install_mcp_server.restart_runtime_processes(target_dir, reap_all=True)
    assert calls[-1] == ([target_dir], True)


def test_refresh_accessibility_bus_restarts_user_atspi(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    calls: list[list[str]] = []

    def fake_which(name: str) -> str | None:
        return f"/usr/bin/{name}" if name in {"pkill", "systemctl"} else None

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        return subprocess.CompletedProcess(argv, returncode=0, stdout="", stderr="")

    monkeypatch.setattr(install_mcp_server.sys, "platform", "linux")
    monkeypatch.setenv("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus")
    monkeypatch.setenv("XDG_RUNTIME_DIR", "/run/user/1000")
    monkeypatch.setenv("USER", "bex")
    _stub_current_unix_user(monkeypatch, "bex")
    monkeypatch.setattr(install_mcp_server.shutil, "which", fake_which)
    monkeypatch.setattr(install_mcp_server.subprocess, "run", fake_run)

    install_mcp_server.refresh_accessibility_bus()

    assert calls == [
        [
            "/usr/bin/pkill",
            "-u",
            "bex",
            "-f",
            r"(^|/)at-spi2-registryd( |$)",
        ],
        ["/usr/bin/systemctl", "--user", "restart", "at-spi-dbus-bus.service"],
    ]
    assert "Refreshed user AT-SPI accessibility bus." in capsys.readouterr().out


def _patch_input_helper_linux(monkeypatch: pytest.MonkeyPatch) -> list[list[str]]:
    calls: list[list[str]] = []
    monkeypatch.setattr(install_mcp_server.sys, "platform", "linux")
    monkeypatch.setattr(
        install_mcp_server, "current_platform", lambda: install_mcp_server.LINUX_X64
    )
    monkeypatch.setattr(install_mcp_server, "require_root_owned_ancestors", lambda _path: None)
    monkeypatch.setattr(install_mcp_server, "run_sudo", lambda args: calls.append(list(args)))
    return calls


def test_install_input_helper_service_installs_root_owned_binary(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    target_dir = tmp_path / "sky-cua"
    helper = target_dir / "bin" / "sky-cua-input-helper"
    helper.parent.mkdir(parents=True)
    helper.write_bytes(b"helper")
    calls = _patch_input_helper_linux(monkeypatch)

    install_mcp_server.install_input_helper_service(target_dir, socket_group="sky-test")

    unit = (target_dir / "sky-cua-input-helper.service").read_text(encoding="utf-8")
    assert "ExecStart=/usr/lib/sky-cua/sky-cua-input-helper serve" in unit
    assert str(target_dir) not in unit
    env = (target_dir / "input-helper.env").read_text(encoding="utf-8")
    assert "SKY_CUA_INPUT_HELPER_SOCKET_GROUP=sky-test" in env
    assert calls == [
        [
            "install",
            "-D",
            "-o",
            "root",
            "-g",
            "root",
            "-m",
            "0755",
            str(helper),
            str(install_mcp_server.INPUT_HELPER_SYSTEM_PATH),
        ],
        [
            "install",
            "-D",
            "-m",
            "0644",
            str(target_dir / "input-helper.env"),
            "/etc/sky-cua/input-helper.env",
        ],
        [
            "install",
            "-D",
            "-m",
            "0644",
            str(target_dir / "sky-cua-input-helper.service"),
            "/etc/systemd/system/sky-cua-input-helper.service",
        ],
        ["systemctl", "daemon-reload"],
        ["systemctl", "enable", "--now", "sky-cua-input-helper.service"],
        ["systemctl", "restart", "sky-cua-input-helper.service"],
    ]
    assert str(install_mcp_server.INPUT_HELPER_SYSTEM_PATH) in capsys.readouterr().out


def test_install_input_helper_service_requires_built_binary(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target_dir = tmp_path / "sky-cua"
    target_dir.mkdir()
    calls = _patch_input_helper_linux(monkeypatch)

    with pytest.raises(FileNotFoundError):
        install_mcp_server.install_input_helper_service(target_dir, socket_group="sky-test")

    assert calls == []


@pytest.mark.skipif(os.geteuid() == 0, reason="runs as root")
def test_require_root_owned_ancestors_rejects_user_owned_parent(tmp_path: Path) -> None:
    with pytest.raises(RuntimeError):
        install_mcp_server.require_root_owned_ancestors(tmp_path / "x" / "helper")


def test_require_root_owned_ancestors_rejects_world_writable_root_dir(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    world_writable_root_dir = os.stat_result((stat.S_IFDIR | 0o777, 0, 0, 0, 0, 0, 0, 0, 0, 0))
    monkeypatch.setattr(Path, "stat", lambda _self, **_kwargs: world_writable_root_dir)

    with pytest.raises(RuntimeError):
        install_mcp_server.require_root_owned_ancestors(tmp_path / "x" / "helper")


def test_require_root_owned_ancestors_accepts_root_owned_parents(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    root_dir = os.stat_result((stat.S_IFDIR | 0o755, 0, 0, 0, 0, 0, 0, 0, 0, 0))
    monkeypatch.setattr(Path, "stat", lambda _self, **_kwargs: root_dir)

    install_mcp_server.require_root_owned_ancestors(tmp_path / "x" / "helper")


def test_refresh_accessibility_bus_skips_without_user_session(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[list[str]] = []

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        return subprocess.CompletedProcess(argv, returncode=0, stdout="", stderr="")

    monkeypatch.setattr(install_mcp_server.sys, "platform", "linux")
    monkeypatch.delenv("DBUS_SESSION_BUS_ADDRESS", raising=False)
    monkeypatch.setenv("XDG_RUNTIME_DIR", "/run/user/1000")
    monkeypatch.setattr(install_mcp_server.shutil, "which", lambda name: f"/usr/bin/{name}")
    monkeypatch.setattr(install_mcp_server.subprocess, "run", fake_run)

    install_mcp_server.refresh_accessibility_bus()

    assert calls == []


def test_refresh_accessibility_bus_skips_on_non_linux(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[list[str]] = []

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        return subprocess.CompletedProcess(argv, returncode=0, stdout="", stderr="")

    monkeypatch.setattr(install_mcp_server.sys, "platform", "darwin")
    monkeypatch.setenv("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus")
    monkeypatch.setenv("XDG_RUNTIME_DIR", "/run/user/1000")
    monkeypatch.setenv("USER", "bex")
    monkeypatch.setattr(install_mcp_server.shutil, "which", lambda name: f"/usr/bin/{name}")
    monkeypatch.setattr(install_mcp_server.subprocess, "run", fake_run)

    install_mcp_server.refresh_accessibility_bus()

    assert calls == []


def test_refresh_accessibility_bus_skips_pkill_when_systemctl_missing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[list[str]] = []

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        return subprocess.CompletedProcess(argv, returncode=0, stdout="", stderr="")

    monkeypatch.setattr(install_mcp_server.sys, "platform", "linux")
    monkeypatch.setenv("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus")
    monkeypatch.setenv("XDG_RUNTIME_DIR", "/run/user/1000")
    monkeypatch.setenv("USER", "bex")
    monkeypatch.setattr(
        install_mcp_server.shutil,
        "which",
        lambda name: "/usr/bin/pkill" if name == "pkill" else None,
    )
    monkeypatch.setattr(install_mcp_server.subprocess, "run", fake_run)

    install_mcp_server.refresh_accessibility_bus()

    assert calls == []


def test_refresh_accessibility_bus_warns_when_systemctl_fails(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    calls: list[list[str]] = []

    def fake_run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        if argv[0] == "/usr/bin/systemctl":
            return subprocess.CompletedProcess(
                argv, returncode=1, stdout="", stderr="unit not found"
            )
        return subprocess.CompletedProcess(argv, returncode=0, stdout="", stderr="")

    monkeypatch.setattr(install_mcp_server.sys, "platform", "linux")
    monkeypatch.setenv("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus")
    monkeypatch.setenv("XDG_RUNTIME_DIR", "/run/user/1000")
    monkeypatch.setenv("USER", "bex")
    _stub_current_unix_user(monkeypatch, "bex")
    monkeypatch.setattr(
        install_mcp_server.shutil,
        "which",
        lambda name: f"/usr/bin/{name}" if name in {"pkill", "systemctl"} else None,
    )
    monkeypatch.setattr(install_mcp_server.subprocess, "run", fake_run)

    install_mcp_server.refresh_accessibility_bus()

    assert calls == [
        [
            "/usr/bin/pkill",
            "-u",
            "bex",
            "-f",
            r"(^|/)at-spi2-registryd( |$)",
        ],
        ["/usr/bin/systemctl", "--user", "restart", "at-spi-dbus-bus.service"],
    ]
    outerr = capsys.readouterr()
    assert "warning: could not refresh user AT-SPI accessibility bus" in outerr.err
    assert "unit not found" in outerr.err


def test_generic_mcp_main_can_restart_runtime_after_install(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target_dir = tmp_path / "installed"
    client_path = target_dir / "bin" / "sky-cua-client"
    restarted: list[Path] = []

    monkeypatch.setattr(
        sys, "argv", ["install_mcp_server.py", "--target-dir", str(target_dir), "--restart-runtime"]
    )
    monkeypatch.setattr(install_mcp_server, "install_binaries", lambda _target_dir: client_path)
    monkeypatch.setattr(
        install_mcp_server,
        "write_mcp_json",
        lambda target, _config: target / ".mcp.json",
    )
    monkeypatch.setattr(
        install_mcp_server,
        "restart_runtime_processes",
        lambda target, **_kwargs: restarted.append(target),
    )
    monkeypatch.setattr(install_mcp_server, "print_next_steps", lambda *_args: None)

    assert install_mcp_server.main() == 0
    assert restarted == [target_dir.resolve()]


def test_generic_mcp_main_stops_windows_runtime_before_binary_copy(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target_dir = tmp_path / "installed"
    client_path = target_dir / "bin" / "sky-cua-client.exe"
    events: list[str] = []

    monkeypatch.setattr(
        sys,
        "argv",
        ["install_mcp_server.py", "--target-dir", str(target_dir), "--restart-runtime"],
    )
    monkeypatch.setattr(install_mcp_server.sys, "platform", "win32")
    monkeypatch.setattr(
        install_mcp_server,
        "restart_runtime_processes",
        lambda _target, **_kwargs: events.append("restart"),
    )

    def fake_install_binaries(_target_dir: Path) -> Path:
        events.append("install")
        return client_path

    monkeypatch.setattr(install_mcp_server, "install_binaries", fake_install_binaries)
    monkeypatch.setattr(
        install_mcp_server,
        "write_mcp_json",
        lambda target, _config: target / ".mcp.json",
    )
    monkeypatch.setattr(install_mcp_server, "print_next_steps", lambda *_args: None)

    assert install_mcp_server.main() == 0
    assert events == ["restart", "install", "restart"]


def test_generic_mcp_next_steps_document_restart_runtime(
    capsys: pytest.CaptureFixture[str],
) -> None:
    target_dir = Path("/tmp/sky-cua-install")
    client_path = target_dir / "bin" / "sky-cua-client"
    config_path = target_dir / "opencode.json"

    install_mcp_server.print_next_steps("opencode", target_dir, client_path, config_path)
    install_mcp_server.print_next_steps("pi", target_dir, client_path, target_dir / "pi_mcp.json")
    install_mcp_server.print_next_steps(
        "openclaw", target_dir, client_path, target_dir / "openclaw_mcp.json"
    )
    install_mcp_server.print_next_steps(
        "hermes", target_dir, client_path, Path("/tmp/hermes/config.yaml")
    )

    output = capsys.readouterr().out
    assert "--restart-runtime" in output
    assert "Restart or reload the OpenCode session" in output
    assert "Restart Pi or run /reload" in output
    assert "~/.agents/skills" in output
    assert "~/.pi/agent/skills" not in output
    assert "live_openclaw_mcp_smoke.py" in output
    assert "hermes mcp test sky_cua" in output
    assert "~/.openclaw/workspace/skills" not in output


def test_opencode_install_configures_browser_tools_without_enable_flag(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv(_install_shared.BROWSER_SELECTION_ENV, raising=False)
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"

    config_path = install_mcp_server.install_opencode(target_dir, client_path)

    config = json.loads(config_path.read_text(encoding="utf-8"))
    env = config["mcp"]["sky_cua"]["environment"]
    # SKY_CUA_REPO_ROOT is no longer pinned; sky-cua auto-detects it at startup.
    # The operator may still set it to override (it remains in the env_vars allowlist).
    assert "SKY_CUA_REPO_ROOT" not in env
    assert _install_shared.BROWSER_SELECTION_ENV not in env


def test_hermes_install_manages_both_servers_and_skills_idempotently(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "installed"
    client_path = target_dir / "bin/sky-cua-client"
    node_repl = target_dir / "bin/node_repl"
    client_path.parent.mkdir(parents=True)
    client_path.write_text("client", encoding="utf-8")
    node_repl.write_text("node_repl", encoding="utf-8")
    hermes_home = tmp_path / "hermes"
    hermes_home.mkdir()
    (hermes_home / "config.yaml").write_text(
        "mcp_servers:\n  unrelated:\n    command: keep-me\n", encoding="utf-8"
    )
    installed_skills: list[Path] = []
    monkeypatch.setattr(install_mcp_server, "install_sky_cua_skills", installed_skills.append)

    config_path = install_mcp_server.install_hermes(
        target_dir,
        client_path,
        hermes_home=hermes_home,
        launch_policy=install_mcp_server.McpLaunchPolicy(browser_eval="on"),
    )
    first = config_path.read_bytes()
    install_mcp_server.install_hermes(
        target_dir,
        client_path,
        hermes_home=hermes_home,
        launch_policy=install_mcp_server.McpLaunchPolicy(browser_eval="on"),
    )

    text = first.decode()
    sky_line = next(line for line in text.splitlines() if line.startswith("  sky_cua: "))
    node_line = next(line for line in text.splitlines() if line.startswith("  node_repl: "))
    sky_cua = json.loads(sky_line.removeprefix("  sky_cua: "))
    node = json.loads(node_line.removeprefix("  node_repl: "))
    assert "  unrelated:\n    command: keep-me\n" in text
    assert sky_cua["command"] == str(client_path)
    assert sky_cua["args"] == ["mcp"]
    # Provenance is now auto-detected from the MCP clientInfo; the installer no
    # longer pins SKY_CUA_MCP_CALLER_PROVENANCE.
    assert install_mcp_server.MCP_CALLER_PROVENANCE_ENV not in sky_cua["env"]
    assert sky_cua["env"][install_mcp_server.MCP_BROWSER_EVAL_ENV] == "on"
    assert node["command"] == str(node_repl)
    assert node["args"] == []
    assert config_path.read_bytes() == first
    assert installed_skills == [hermes_home / "skills", hermes_home / "skills"]
    assert (hermes_home / "AGENTS.md").is_file()
    assert "mcp__node_repl__js" in (hermes_home / "AGENTS.md").read_text(encoding="utf-8")
    assert "hermes" in _install_shared.MCP_HOST_CHOICES


def test_bundle_mode_opencode_does_not_pin_resource_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv(_install_shared.BROWSER_SELECTION_ENV, raising=False)
    bundle_root = tmp_path / "package" / "plugin" / "sky-cua"
    app_index = bundle_root / "resources" / "app-instructions" / "index.json"
    app_index.parent.mkdir(parents=True)
    app_index.write_text('{"entries":[]}\n', encoding="utf-8")
    client_path = tmp_path / "installed" / "bin" / "sky-cua-client"
    monkeypatch.setattr(
        install_mcp_server,
        "install_bundle_binaries",
        lambda _bundle, _target: client_path,
    )

    _client, config_path = install_mcp_server.install_local_mcp_server(
        tmp_path / "installed",
        "opencode",
        bundle_root=bundle_root,
    )

    env = json.loads(config_path.read_text(encoding="utf-8"))["mcp"]["sky_cua"]["environment"]
    # The installer no longer pins SKY_CUA_REPO_ROOT; sky-cua auto-detects its
    # resource root at startup. The bundle still ships app-instructions at its
    # own resource root (co-located for the standalone install via copytree).
    assert "SKY_CUA_REPO_ROOT" not in env
    assert (bundle_root / "resources" / "app-instructions" / "index.json").exists()


def test_bundle_mode_generic_mcp_config_pins_bundle_resource_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bundle_root = tmp_path / "package" / "plugin" / "sky-cua"
    app_index = bundle_root / "resources" / "app-instructions" / "index.json"
    app_index.parent.mkdir(parents=True)
    app_index.write_text('{"entries":[]}\n', encoding="utf-8")
    client_path = tmp_path / "installed" / "bin" / "sky-cua-client"
    monkeypatch.setattr(
        install_mcp_server,
        "install_bundle_binaries",
        lambda _bundle, _target: client_path,
    )

    _client, config_path = install_mcp_server.install_local_mcp_server(
        tmp_path / "installed",
        "generic",
        bundle_root=bundle_root,
    )

    server = json.loads(config_path.read_text(encoding="utf-8"))["mcpServers"]["computer-use"]
    # The installer no longer pins SKY_CUA_REPO_ROOT; it remains in the env_vars
    # allowlist as an optional override only.
    assert "SKY_CUA_REPO_ROOT" not in server["env"]
    assert "SKY_CUA_REPO_ROOT" in server["env_vars"]
    assert (bundle_root / "resources" / "app-instructions" / "index.json").exists()


def test_mcp_launch_policy_uses_cli_persisted_env_default_precedence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    (target_dir / install_mcp_server.MCP_LAUNCH_POLICY_STATE).write_text(
        json.dumps(
            {
                "tool_profile": "compact",
                "browser_eval": "on",
                "model_supports_images": "false",
                "presence_enabled": "on",
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setenv("SKY_CUA_MCP_TOOL_PROFILE", "legacy")
    monkeypatch.setenv(install_mcp_server.MCP_BROWSER_EVAL_ENV, "off")
    monkeypatch.setenv(install_mcp_server.MCP_MODEL_SUPPORTS_IMAGES_ENV, "true")
    monkeypatch.setenv(install_mcp_server.MCP_PRESENCE_ENABLED_ENV, "off")

    policy = install_mcp_server.resolve_mcp_launch_policy(
        target_dir,
        browser_eval="off",
        presence_enabled="off",
    )

    assert policy.browser_eval == "off"
    assert policy.model_supports_images == "false"
    # CLI --presence off wins over persisted "on" and env "off".
    assert policy.presence_enabled == "off"


def test_mcp_launch_policy_presence_defaults_on_and_round_trips(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    monkeypatch.delenv(install_mcp_server.MCP_PRESENCE_ENABLED_ENV, raising=False)

    # No CLI, no persisted state, no env: presence stays unset but env() emits "1".
    default_policy = install_mcp_server.resolve_mcp_launch_policy(target_dir)
    assert default_policy.presence_enabled is None
    assert default_policy.env()[install_mcp_server.MCP_PRESENCE_ENABLED_ENV] == "1"

    # Explicit off emits "0" and survives a persist round-trip.
    off_policy = install_mcp_server.McpLaunchPolicy(presence_enabled="off")
    assert off_policy.env()[install_mcp_server.MCP_PRESENCE_ENABLED_ENV] == "0"
    install_mcp_server.write_mcp_launch_policy_state(target_dir, off_policy)
    reloaded = install_mcp_server.resolve_mcp_launch_policy(target_dir)
    assert reloaded.presence_enabled == "off"
    assert reloaded.env()[install_mcp_server.MCP_PRESENCE_ENABLED_ENV] == "0"


def test_mcp_launch_policy_rejects_invalid_recognized_env(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(install_mcp_server.MCP_BROWSER_EVAL_ENV, "tiny")

    with pytest.raises(ValueError, match="SKY_CUA_BROWSER_EVAL"):
        install_mcp_server.resolve_mcp_launch_policy(tmp_path / "installed")


def test_generic_mcp_config_pins_canonical_launch_policy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "installed"
    client_path = target_dir / "bin" / "sky-cua-client"
    policy = install_mcp_server.McpLaunchPolicy(
        browser_eval="on",
        model_supports_images="false",
    )
    monkeypatch.setenv("SKY_CUA_SURFACES", "browser")

    config = install_mcp_server.generate_mcp_config(client_path, target_dir, launch_policy=policy)
    server = config["mcpServers"]["computer-use"]  # type: ignore[index]

    assert "SKY_CUA_MCP_TOOL_PROFILE" not in server["env"]  # type: ignore[operator]
    assert server["env"][install_mcp_server.MCP_BROWSER_EVAL_ENV] == "on"  # type: ignore[index]
    assert server["env"][install_mcp_server.MCP_MODEL_SUPPORTS_IMAGES_ENV] == "false"  # type: ignore[index]
    assert server["env"][install_mcp_server.MCP_PRESENCE_ENABLED_ENV] == "1"  # type: ignore[index]
    assert "SKY_CUA_SURFACES" not in server["env"]  # type: ignore[operator]
    assert "SKY_CUA_SURFACES" in server["env_vars"]  # type: ignore[operator]
    for name in install_mcp_server.RECOGNIZED_MCP_LAUNCH_ENV:
        assert name in server["env_vars"]  # type: ignore[operator]


def test_pi_wrapper_exports_canonical_launch_policy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "installed"
    client_path = target_dir / "bin" / "sky-cua-client"
    monkeypatch.setenv("PATH", "/usr/local/bin:/usr/bin:/bin")
    policy = install_mcp_server.McpLaunchPolicy(
        browser_eval="on",
        model_supports_images="false",
    )

    install_mcp_server.install_pi(
        target_dir,
        client_path,
        pi_agent_dir=tmp_path / "pi-agent",
        launch_policy=policy,
    )

    wrapper_text = (target_dir / "pi_mcp_wrapper.sh").read_text(encoding="utf-8")
    assert wrapper_text.startswith("#!/bin/bash\n")
    assert "export PATH=/usr/local/bin:/usr/bin:/bin\n" in wrapper_text
    assert "SKY_CUA_MCP_TOOL_PROFILE" not in wrapper_text
    assert "export SKY_CUA_BROWSER_EVAL=on\n" in wrapper_text
    assert "export SKY_CUA_MODEL_SUPPORTS_IMAGES=false\n" in wrapper_text
    assert "export SKY_CUA_PRESENCE_ENABLED=1\n" in wrapper_text


def test_host_adapters_do_not_forward_caller_provenance(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Caller provenance is auto-detected from the MCP clientInfo at runtime, so
    # no host adapter must forward SKY_CUA_MCP_CALLER_PROVENANCE.
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"
    env_name = install_mcp_server.MCP_CALLER_PROVENANCE_ENV

    generic = install_mcp_server.generate_mcp_config(client_path, target_dir)
    generic_env = generic["mcpServers"]["computer-use"]["env"]  # type: ignore[index]
    assert env_name not in generic_env  # type: ignore[index]

    opencode_path = install_mcp_server.install_opencode(target_dir, client_path)
    opencode_env = json.loads(opencode_path.read_text(encoding="utf-8"))["mcp"]["sky_cua"][
        "environment"
    ]
    assert env_name not in opencode_env

    claude_desktop_path = install_mcp_server.install_claude_desktop(target_dir, client_path)
    claude_desktop_env = json.loads(claude_desktop_path.read_text(encoding="utf-8"))["mcpServers"][
        "computer-use"
    ]["env"]
    assert env_name not in claude_desktop_env

    monkeypatch.setattr(install_mcp_server.shutil, "which", lambda _name: None)
    claude_code_path = install_mcp_server.install_claude_code(
        target_dir, client_path, claude_config_dir=tmp_path / "missing-claude-home"
    )
    claude_code_env = json.loads(claude_code_path.read_text(encoding="utf-8"))["mcpServers"][
        "sky-cua"
    ]["env"]
    assert env_name not in claude_code_env

    pi_path = install_mcp_server.install_pi(
        target_dir, client_path, pi_agent_dir=tmp_path / "missing-pi-home"
    )
    wrapper_path = Path(
        json.loads(pi_path.read_text(encoding="utf-8"))["mcpServers"]["sky_cua"]["command"]
    )
    wrapper_text = wrapper_path.read_text(encoding="utf-8")
    assert f"export {env_name}=" not in wrapper_text


def test_pi_provenance_install_is_idempotent_and_preserves_unrelated_config(
    tmp_path: Path,
) -> None:
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"
    agent_dir = tmp_path / "pi-agent"
    agent_dir.mkdir()
    config_path = agent_dir / "mcp.json"
    config_path.write_text(
        json.dumps({"mcpServers": {"context7": {"command": "context7", "env": {"KEEP": "1"}}}})
        + "\n",
        encoding="utf-8",
    )

    install_mcp_server.install_pi(target_dir, client_path, pi_agent_dir=agent_dir)
    first_wrapper = (target_dir / "pi_mcp_wrapper.sh").read_bytes()
    first_config = config_path.read_bytes()
    install_mcp_server.install_pi(target_dir, client_path, pi_agent_dir=agent_dir)

    assert (target_dir / "pi_mcp_wrapper.sh").read_bytes() == first_wrapper
    assert config_path.read_bytes() == first_config
    merged = json.loads(first_config)
    assert merged["mcpServers"]["context7"] == {
        "command": "context7",
        "env": {"KEEP": "1"},
    }


def test_direct_and_opencode_provenance_configs_are_idempotent(tmp_path: Path) -> None:
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"

    direct = install_mcp_server.generate_mcp_config(client_path, target_dir)
    direct_path = install_mcp_server.write_mcp_json(target_dir, direct)
    first_direct = direct_path.read_bytes()
    install_mcp_server.write_mcp_json(
        target_dir, install_mcp_server.generate_mcp_config(client_path, target_dir)
    )

    opencode_path = install_mcp_server.install_opencode(target_dir, client_path)
    first_opencode = opencode_path.read_bytes()
    install_mcp_server.install_opencode(target_dir, client_path)

    assert direct_path.read_bytes() == first_direct
    assert opencode_path.read_bytes() == first_opencode


def test_browser_control_runtime_env_is_optional_forwarded_and_idempotent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"
    control_mode = install_mcp_server.MCP_BROWSER_CONTROL_MODE_ENV
    socket_path = install_mcp_server.MCP_CODEX_BROWSER_SOCKET_PATH_ENV
    removed_transport = "SKY_CUA_BROWSER_BRIDGE_TRANSPORT"
    for name in install_mcp_server.OPTIONAL_MCP_RUNTIME_ENV:
        monkeypatch.delenv(name, raising=False)

    default_direct = install_mcp_server.generate_mcp_config(client_path, target_dir)
    default_direct_env = default_direct["mcpServers"]["computer-use"]["env"]  # type: ignore[index]
    assert control_mode not in default_direct_env
    assert socket_path not in default_direct_env
    assert control_mode in default_direct["mcpServers"]["computer-use"]["env_vars"]  # type: ignore[index]
    assert socket_path in default_direct["mcpServers"]["computer-use"]["env_vars"]  # type: ignore[index]

    default_opencode_path = install_mcp_server.install_opencode(target_dir, client_path)
    default_opencode_env = json.loads(default_opencode_path.read_text(encoding="utf-8"))["mcp"][
        "sky_cua"
    ]["environment"]
    assert control_mode not in default_opencode_env
    assert socket_path not in default_opencode_env

    install_mcp_server.install_pi(
        target_dir, client_path, pi_agent_dir=tmp_path / "missing-pi-home"
    )
    default_wrapper = (target_dir / "pi_mcp_wrapper.sh").read_text(encoding="utf-8")
    assert control_mode not in default_wrapper
    assert socket_path not in default_wrapper

    monkeypatch.setenv(control_mode, "hybrid")
    monkeypatch.setenv(socket_path, "/run/user/1000/sky cua/codex-browser.sock")
    monkeypatch.setenv("WAYLAND_DISPLAY", " wayland-0 ")
    monkeypatch.setenv("DISPLAY", "   ")

    direct = install_mcp_server.generate_mcp_config(client_path, target_dir)
    direct_env = direct["mcpServers"]["computer-use"]["env"]  # type: ignore[index]
    assert direct_env[control_mode] == "hybrid"  # type: ignore[index]
    assert direct_env[socket_path] == "/run/user/1000/sky cua/codex-browser.sock"  # type: ignore[index]

    opencode_path = install_mcp_server.install_opencode(target_dir, client_path)
    first_opencode = opencode_path.read_bytes()
    opencode_env = json.loads(first_opencode)["mcp"]["sky_cua"]["environment"]
    assert opencode_env[control_mode] == "hybrid"
    assert opencode_env[socket_path] == "/run/user/1000/sky cua/codex-browser.sock"
    # Session variables (WAYLAND_DISPLAY/DISPLAY) are inherited by the spawned
    # MCP child at runtime, not pinned in the environment block.
    assert "WAYLAND_DISPLAY" not in opencode_env
    assert "DISPLAY" not in opencode_env
    assert "DISPLAY" not in opencode_env
    install_mcp_server.install_opencode(target_dir, client_path)
    assert opencode_path.read_bytes() == first_opencode

    pi_path = install_mcp_server.install_pi(
        target_dir, client_path, pi_agent_dir=tmp_path / "missing-pi-home"
    )
    first_pi_config = pi_path.read_bytes()
    first_wrapper = (target_dir / "pi_mcp_wrapper.sh").read_bytes()
    wrapper_text = first_wrapper.decode()
    assert f"export {control_mode}=hybrid\n" in wrapper_text
    assert f"export {socket_path}='/run/user/1000/sky cua/codex-browser.sock'\n" in wrapper_text
    install_mcp_server.install_pi(
        target_dir, client_path, pi_agent_dir=tmp_path / "missing-pi-home"
    )
    assert pi_path.read_bytes() == first_pi_config
    assert (target_dir / "pi_mcp_wrapper.sh").read_bytes() == first_wrapper

    rendered = json.dumps([default_direct, direct, opencode_env]) + wrapper_text
    assert removed_transport not in rendered


def test_codex_exec_plugin_mention_rejects_stale_compat_root(tmp_path: Path) -> None:
    codex_home = tmp_path / "codex-home"
    latest = codex_home / "plugins" / "cache" / "openai-bundled" / "computer-use" / "latest"
    latest.mkdir(parents=True)
    (latest / ".mcp.json").write_text(
        json.dumps(
            {
                "mcpServers": {
                    "computer-use": {
                        "command": str(tmp_path / "old" / "bin" / "sky-cua-client"),
                        "args": ["mcp"],
                    }
                }
            }
        ),
        encoding="utf-8",
    )

    assert _codex_exec.plugin_mention(codex_home) == _codex_exec.LOCAL_PLUGIN_MENTION

    payload = plugin_bundle.installed_plugin_root(codex_home)
    (payload / "bin").mkdir(parents=True)
    (latest / ".mcp.json").write_text(
        json.dumps(
            {
                "mcpServers": {
                    "computer-use": {
                        "command": str((payload / "bin" / "sky-cua-client").resolve()),
                        "args": ["mcp"],
                    }
                }
            }
        ),
        encoding="utf-8",
    )

    assert _codex_exec.plugin_mention(codex_home) == _codex_exec.COMPAT_PLUGIN_MENTION


def test_host_installers_do_not_inject_browser_selection_env(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Browser selection lives in the machine config file, not in every host
    # registration's environment.
    monkeypatch.setenv(_install_shared.BROWSER_SELECTION_ENV, "brave")
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"

    opencode_path = install_mcp_server.install_opencode(target_dir, client_path)
    desktop_path = install_mcp_server.install_claude_desktop(target_dir, client_path)

    opencode_env = json.loads(opencode_path.read_text(encoding="utf-8"))["mcp"]["sky_cua"][
        "environment"
    ]
    desktop_env = json.loads(desktop_path.read_text(encoding="utf-8"))["mcpServers"][
        "computer-use"
    ]["env"]
    assert _install_shared.BROWSER_SELECTION_ENV not in opencode_env
    assert _install_shared.BROWSER_SELECTION_ENV not in desktop_env


def test_claude_code_permissions_deny_builtin_and_approve_sky_cua(tmp_path: Path) -> None:
    claude_dir = tmp_path / ".claude"

    settings_path = install_mcp_server.configure_claude_code_permissions(claude_dir)

    assert settings_path == claude_dir / "settings.json"
    settings = json.loads((claude_dir / "settings.json").read_text(encoding="utf-8"))
    assert settings["permissions"]["deny"] == list(install_mcp_server.CLAUDE_CODE_DENY_RULES)
    assert settings["permissions"]["allow"] == list(install_mcp_server.CLAUDE_CODE_ALLOW_RULES)


def test_claude_code_permissions_preserve_existing_and_idempotent(tmp_path: Path) -> None:
    claude_dir = tmp_path / ".claude"
    claude_dir.mkdir()
    settings_path = claude_dir / "settings.json"
    settings_path.write_text(
        json.dumps(
            {
                "model": "claude-fable-5",
                "permissions": {"deny": ["Bash(rm -rf /)"], "allow": ["Read"]},
            },
            indent=2,
        ),
        encoding="utf-8",
    )

    assert install_mcp_server.configure_claude_code_permissions(claude_dir) == settings_path
    settings = json.loads(settings_path.read_text(encoding="utf-8"))
    # Unrelated keys and pre-existing rules survive; new rules are appended.
    assert settings["model"] == "claude-fable-5"
    assert settings["permissions"]["deny"] == [
        "Bash(rm -rf /)",
        *install_mcp_server.CLAUDE_CODE_DENY_RULES,
    ]
    assert settings["permissions"]["allow"] == ["Read", *install_mcp_server.CLAUDE_CODE_ALLOW_RULES]

    # A second run adds no duplicates and does not rewrite the file.
    before = settings_path.read_text(encoding="utf-8")
    assert install_mcp_server.configure_claude_code_permissions(claude_dir) == settings_path
    assert settings_path.read_text(encoding="utf-8") == before


def test_claude_code_permissions_refuse_unparseable_settings(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    claude_dir = tmp_path / ".claude"
    claude_dir.mkdir()
    settings_path = claude_dir / "settings.json"
    settings_path.write_text("{ not json", encoding="utf-8")

    assert install_mcp_server.configure_claude_code_permissions(claude_dir) is None

    assert "fails JSON validation" in capsys.readouterr().err
    assert settings_path.read_text(encoding="utf-8") == "{ not json"


def test_claude_code_permissions_refuse_non_object_permissions(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    claude_dir = tmp_path / ".claude"
    claude_dir.mkdir()
    settings_path = claude_dir / "settings.json"
    settings_path.write_text(json.dumps({"permissions": ["not-an-object"]}), encoding="utf-8")
    original = settings_path.read_text(encoding="utf-8")

    assert install_mcp_server.configure_claude_code_permissions(claude_dir) is None

    assert "'permissions' is not a JSON object" in capsys.readouterr().err
    assert settings_path.read_text(encoding="utf-8") == original


def test_claude_code_permissions_refuse_non_utf8_settings(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    claude_dir = tmp_path / ".claude"
    claude_dir.mkdir()
    settings_path = claude_dir / "settings.json"
    settings_path.write_bytes(b"\xff\xfe not utf-8")

    assert install_mcp_server.configure_claude_code_permissions(claude_dir) is None

    assert "cannot read existing file" in capsys.readouterr().err
    assert settings_path.read_bytes() == b"\xff\xfe not utf-8"


def test_claude_code_permissions_refuse_non_list_rules(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    claude_dir = tmp_path / ".claude"
    claude_dir.mkdir()
    settings_path = claude_dir / "settings.json"
    settings_path.write_text(json.dumps({"permissions": {"deny": "all"}}), encoding="utf-8")
    original = settings_path.read_text(encoding="utf-8")

    assert install_mcp_server.configure_claude_code_permissions(claude_dir) is None

    assert "permissions.deny is not a JSON array" in capsys.readouterr().err
    assert settings_path.read_text(encoding="utf-8") == original


def test_claude_code_permissions_refuse_non_object_top_level(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    claude_dir = tmp_path / ".claude"
    claude_dir.mkdir()
    settings_path = claude_dir / "settings.json"
    settings_path.write_text(json.dumps([1, 2, 3]), encoding="utf-8")
    original = settings_path.read_text(encoding="utf-8")

    assert install_mcp_server.configure_claude_code_permissions(claude_dir) is None

    assert "top-level value is not a JSON object" in capsys.readouterr().err
    assert settings_path.read_text(encoding="utf-8") == original


def test_claude_code_install_writes_settings_permissions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # No claude CLI on PATH: registration is skipped but the settings.json
    # permission policy is still written.
    monkeypatch.setattr(install_mcp_server.shutil, "which", lambda _name: None)
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"
    claude_dir = tmp_path / ".claude"  # absent -> skills copy skipped, settings created

    install_mcp_server.install_claude_code(target_dir, client_path, claude_dir)

    settings = json.loads((claude_dir / "settings.json").read_text(encoding="utf-8"))
    assert settings["permissions"]["deny"] == list(install_mcp_server.CLAUDE_CODE_DENY_RULES)
    assert settings["permissions"]["allow"] == list(install_mcp_server.CLAUDE_CODE_ALLOW_RULES)


def test_install_local_mcp_server_threads_claude_config_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The claude-code dispatch must forward claude_config_dir to install_claude_code.
    monkeypatch.delenv(_install_shared.BROWSER_SELECTION_ENV, raising=False)
    client_path = tmp_path / "bin" / "sky-cua-client"
    monkeypatch.setattr(install_mcp_server, "install_binaries", lambda _target: client_path)
    received: dict[str, object] = {}

    def spy(
        target_dir: Path,
        client: Path,
        claude_config_dir: Path | None = None,
        resource_root: Path | None = None,
        launch_policy: install_mcp_server.McpLaunchPolicy | None = None,
    ) -> Path:
        received["claude_config_dir"] = claude_config_dir
        received["resource_root"] = resource_root
        received["launch_policy"] = launch_policy
        return target_dir / "claude_code_mcp.json"

    monkeypatch.setattr(install_mcp_server, "install_claude_code", spy)
    config_dir = tmp_path / "custom-claude"

    install_mcp_server.install_local_mcp_server(
        tmp_path / "target", "claude-code", claude_config_dir=config_dir
    )

    assert received["claude_config_dir"] == config_dir
    assert received["resource_root"] == _install_shared.REPO_ROOT.resolve()
    assert isinstance(received["launch_policy"], install_mcp_server.McpLaunchPolicy)


def test_durable_surface_policy_reconciles_installed_skills(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    config_path = tmp_path / "sky-cua.toml"
    monkeypatch.setenv(_install_shared.MACHINE_CONFIG_PATH_ENV, str(config_path))
    monkeypatch.setenv("SKY_CUA_SURFACES", "browser")
    config_path.write_text(
        "[surfaces]\ndesktop = true\nbrowser = false\nphone = true\n",
        encoding="utf-8",
    )
    assert _install_shared.durable_enabled_surfaces() == frozenset({"desktop", "phone"})

    skills_dir = tmp_path / "skills"
    unrelated = skills_dir / "my-own-skill"
    unrelated.mkdir(parents=True)
    (unrelated / "SKILL.md").write_text("mine", encoding="utf-8")
    _install_shared.install_sky_cua_skills(skills_dir)
    assert (skills_dir / "computer-use/SKILL.md").is_file()
    assert not (skills_dir / "browser-use").exists()
    assert (skills_dir / "phone-use/SKILL.md").is_file()
    assert unrelated.is_dir()

    config_path.write_text(
        "[surfaces]\ndesktop = true\nbrowser = true\nphone = true\n\n[phone]\nenabled = false\n",
        encoding="utf-8",
    )
    _install_shared.install_sky_cua_skills(skills_dir)
    assert (skills_dir / "computer-use/SKILL.md").is_file()
    assert (skills_dir / "browser-use/SKILL.md").is_file()
    assert not (skills_dir / "phone-use").exists()
    assert unrelated.is_dir()

    config_path.write_text("[surfaces]\nbrowesr = false\n", encoding="utf-8")
    with pytest.raises(ValueError, match="browesr"):
        _install_shared.durable_enabled_surfaces()


def test_machine_config_seeding_writes_and_updates_browser(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import tomllib

    config_path = tmp_path / "sky-cua.toml"
    monkeypatch.setenv(_install_shared.MACHINE_CONFIG_PATH_ENV, str(config_path))
    monkeypatch.setenv(_install_shared.BROWSER_SELECTION_ENV, "brave")
    monkeypatch.delenv(_install_shared.CODEX_BROWSER_SOCKET_PATH_ENV, raising=False)

    assert _install_shared.seed_machine_config_from_environment() == config_path
    assert tomllib.loads(config_path.read_text(encoding="utf-8"))["browser"] == "brave"

    # Existing unrelated keys survive a selection change.
    config_path.write_text('future_knob = 3\nbrowser = "chrome"\n', encoding="utf-8")
    monkeypatch.setenv(_install_shared.BROWSER_SELECTION_ENV, "brave")
    assert _install_shared.seed_machine_config_from_environment() == config_path
    parsed = tomllib.loads(config_path.read_text(encoding="utf-8"))
    assert parsed == {"future_knob": 3, "browser": "brave"}

    # Same value is a no-op; unset env never writes.
    before = config_path.read_text(encoding="utf-8")
    assert _install_shared.seed_machine_config_from_environment() == config_path
    assert config_path.read_text(encoding="utf-8") == before
    monkeypatch.delenv(_install_shared.BROWSER_SELECTION_ENV)
    assert _install_shared.seed_machine_config_from_environment() is None


def test_machine_config_seeding_normalizes_legacy_origin_aliases(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import tomllib

    config_path = tmp_path / "sky-cua.toml"
    monkeypatch.setenv(_install_shared.MACHINE_CONFIG_PATH_ENV, str(config_path))
    monkeypatch.setenv(_install_shared.BROWSER_SELECTION_ENV, "brave-origin")

    assert _install_shared.seed_machine_config_from_environment() == config_path
    assert tomllib.loads(config_path.read_text(encoding="utf-8"))["browser"] == "brave"


def test_machine_config_seeding_persists_browser_control_idempotently(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import tomllib

    config_path = tmp_path / "sky-cua.toml"
    original = (
        "future_knob = 3\n\n[phone]\nenabled = true\n\n[browser_control]\n"
        'mode = "legacy"\nfuture_control_knob = "keep"\n'
    )
    config_path.write_text(original, encoding="utf-8")
    monkeypatch.setenv(_install_shared.MACHINE_CONFIG_PATH_ENV, str(config_path))
    monkeypatch.delenv(_install_shared.BROWSER_SELECTION_ENV, raising=False)
    monkeypatch.setenv(_install_shared.BROWSER_CONTROL_MODE_ENV, "hybrid")
    monkeypatch.setenv(_install_shared.CODEX_BROWSER_SOCKET_PATH_ENV, "/run/user/1000/codex.sock")

    assert _install_shared.seed_machine_config_from_environment() == config_path
    first = config_path.read_bytes()
    parsed = tomllib.loads(first.decode())
    assert parsed["future_knob"] == 3
    assert parsed["phone"] == {"enabled": True}
    assert parsed["browser_control"] == {
        "mode": "hybrid",
        "future_control_knob": "keep",
        "codex_socket_path": "/run/user/1000/codex.sock",
    }

    assert _install_shared.seed_machine_config_from_environment() == config_path
    assert config_path.read_bytes() == first

    # Per-field seeding does not erase a durable path when only mode is explicit.
    monkeypatch.delenv(_install_shared.CODEX_BROWSER_SOCKET_PATH_ENV)
    monkeypatch.setenv(_install_shared.BROWSER_CONTROL_MODE_ENV, "strict")
    assert _install_shared.seed_machine_config_from_environment() == config_path
    parsed = tomllib.loads(config_path.read_text(encoding="utf-8"))
    assert parsed["browser_control"]["mode"] == "strict"
    assert parsed["browser_control"]["codex_socket_path"] == "/run/user/1000/codex.sock"


@pytest.mark.parametrize(
    ("key", "value", "message"),
    [
        (_install_shared.BROWSER_CONTROL_MODE_ENV, "automatic", "unsupported"),
        (_install_shared.CODEX_BROWSER_SOCKET_PATH_ENV, "", "must not be empty"),
    ],
)
def test_machine_config_seeding_rejects_invalid_browser_control_atomically(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    key: str,
    value: str,
    message: str,
) -> None:
    config_path = tmp_path / "sky-cua.toml"
    original = 'future_knob = 3\n[browser_control]\nmode = "legacy"\n'
    config_path.write_text(original, encoding="utf-8")
    monkeypatch.setenv(_install_shared.MACHINE_CONFIG_PATH_ENV, str(config_path))
    monkeypatch.delenv(_install_shared.BROWSER_SELECTION_ENV, raising=False)
    monkeypatch.delenv(_install_shared.BROWSER_CONTROL_MODE_ENV, raising=False)
    monkeypatch.delenv(_install_shared.CODEX_BROWSER_SOCKET_PATH_ENV, raising=False)
    monkeypatch.setenv(key, value)

    assert _install_shared.seed_machine_config_from_environment() is None
    assert config_path.read_text(encoding="utf-8") == original
    assert message in capsys.readouterr().err


def test_machine_config_seeding_rejects_unknown_browser(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    config_path = tmp_path / "sky-cua.toml"
    monkeypatch.setenv(_install_shared.MACHINE_CONFIG_PATH_ENV, str(config_path))
    monkeypatch.setenv(_install_shared.BROWSER_SELECTION_ENV, "future-browser")

    assert _install_shared.seed_machine_config_from_environment() is None
    assert not config_path.exists()
    assert "unsupported SKY_CUA_BROWSER" in capsys.readouterr().err


def test_machine_config_seeding_refuses_unparseable_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    config_path = tmp_path / "sky-cua.toml"
    config_path.write_text("browser = ", encoding="utf-8")
    monkeypatch.setenv(_install_shared.MACHINE_CONFIG_PATH_ENV, str(config_path))
    monkeypatch.setenv(_install_shared.BROWSER_SELECTION_ENV, "brave")

    assert _install_shared.seed_machine_config_from_environment() is None

    assert "fails TOML validation" in capsys.readouterr().err
    assert config_path.read_text(encoding="utf-8") == "browser = "


def test_pi_install_merges_mcp_config_without_touching_legacy_skill_root(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(_install_shared.BROWSER_SELECTION_ENV, "brave")
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"
    agent_dir = tmp_path / "pi-agent"
    agent_dir.mkdir()
    (agent_dir / "mcp.json").write_text(
        json.dumps({"mcpServers": {"context7": {"command": "context7"}}}),
        encoding="utf-8",
    )
    legacy_skills = agent_dir / "skills"
    legacy_skills.mkdir()
    (legacy_skills / "sentinel.txt").write_text("untouched\n", encoding="utf-8")

    snippet_path = install_mcp_server.install_pi(target_dir, client_path, agent_dir)

    wrapper = target_dir / "pi_mcp_wrapper.sh"
    wrapper_text = wrapper.read_text(encoding="utf-8")
    assert _install_shared.BROWSER_SELECTION_ENV not in wrapper_text
    assert snippet_path == target_dir / "pi_mcp.json"
    snippet = json.loads(snippet_path.read_text(encoding="utf-8"))
    assert snippet["mcpServers"]["sky_cua"]["command"] == str(wrapper)

    merged = json.loads((agent_dir / "mcp.json").read_text(encoding="utf-8"))
    assert merged["mcpServers"]["context7"] == {"command": "context7"}
    assert merged["mcpServers"]["sky_cua"]["command"] == str(wrapper)
    assert sorted(path.name for path in legacy_skills.iterdir()) == ["sentinel.txt"]
    assert (legacy_skills / "sentinel.txt").read_text(encoding="utf-8") == "untouched\n"


def test_pi_install_preserves_symlinked_mcp_config(
    tmp_path: Path,
) -> None:
    target_dir = tmp_path / "installed"
    target_dir.mkdir()
    client_path = target_dir / "bin" / "sky-cua-client"
    agent_dir = tmp_path / "pi-agent"
    agent_dir.mkdir()
    real_config = tmp_path / "real-mcp.json"
    real_config.write_text(
        json.dumps({"mcpServers": {"context7": {"command": "context7"}}}) + "\n",
        encoding="utf-8",
    )
    config_link = agent_dir / "mcp.json"
    try:
        config_link.symlink_to(real_config)
    except OSError as error:
        pytest.skip(f"symlink creation is unavailable: {error}")

    install_mcp_server.install_pi(target_dir, client_path, agent_dir)

    assert config_link.is_symlink()
    merged = json.loads(real_config.read_text(encoding="utf-8"))
    assert merged["mcpServers"]["context7"] == {"command": "context7"}
    assert merged["mcpServers"]["sky_cua"]["command"] == str(target_dir / "pi_mcp_wrapper.sh")
    assert merged["mcpServers"]["sky_cua"]["args"] == []


def test_generic_mcp_main_rejects_retired_openclaw_host(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target_dir = tmp_path / "installed"
    openclaw_dir = tmp_path / "openclaw"
    client_path = target_dir / "bin" / "sky-cua-client"
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "install_mcp_server.py",
            "--target-dir",
            str(target_dir),
            "--host",
            "openclaw",
            "--openclaw-dir",
            str(openclaw_dir),
        ],
    )
    monkeypatch.setattr(install_mcp_server, "install_binaries", lambda _target_dir: client_path)

    with pytest.raises(SystemExit):
        install_mcp_server.main()


def test_pi_mcp_config_merge_keeps_existing_file_when_replace_fails(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config_path = tmp_path / "mcp.json"
    original = json.dumps({"mcpServers": {"context7": {"command": "context7"}}}) + "\n"
    config_path.write_text(original, encoding="utf-8")

    def fail_replace(_source: Path, _destination: Path) -> None:
        raise OSError("replace failed")

    monkeypatch.setattr(_install_shared.os, "replace", fail_replace)

    with pytest.raises(OSError, match="replace failed"):
        install_mcp_server.merge_pi_mcp_config(
            config_path,
            {"mcpServers": {"sky_cua": {"command": "/tmp/sky-cua-client"}}},
        )

    assert config_path.read_text(encoding="utf-8") == original
    assert not list(tmp_path.glob(".mcp.json.tmp-*"))


def test_pi_mcp_config_merge_preserves_existing_file_permissions(tmp_path: Path) -> None:
    config_path = tmp_path / "mcp.json"
    config_path.write_text(
        json.dumps({"mcpServers": {"context7": {"command": "context7"}}}) + "\n",
        encoding="utf-8",
    )
    config_path.chmod(0o600)

    install_mcp_server.merge_pi_mcp_config(
        config_path,
        {"mcpServers": {"sky_cua": {"command": "/tmp/sky-cua-client"}}},
    )

    assert stat.S_IMODE(config_path.stat().st_mode) == 0o600


def test_replace_tree_atomically_restores_file_destination_when_replace_fails(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source = tmp_path / "source"
    source.mkdir()
    (source / "SKILL.md").write_text("# new\n", encoding="utf-8")
    destination = tmp_path / "skill"
    destination.write_text("# old-file\n", encoding="utf-8")
    real_replace = _install_shared.os.replace

    def fail_new_tree_replace(source_path: Path, destination_path: Path) -> None:
        if (
            Path(source_path).name.startswith(".skill.tmp-")
            and Path(destination_path) == destination
        ):
            raise OSError("replace failed")
        real_replace(source_path, destination_path)

    monkeypatch.setattr(_install_shared.os, "replace", fail_new_tree_replace)

    with pytest.raises(OSError, match="replace failed"):
        _install_shared.replace_tree_atomically(source, destination)

    assert destination.read_text(encoding="utf-8") == "# old-file\n"
    assert not list(tmp_path.glob(".skill.tmp-*"))
    assert not list(tmp_path.glob(".skill.backup-*"))


def test_install_mcp_server_kwin_effect_flag_invokes_helper(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: dict[str, object] = {}

    def fake_deploy(**kwargs: object) -> kwin_effect.ReloadOutcome:
        calls.update(kwargs)
        return kwin_effect.ReloadOutcome(
            converged=True,
            loaded=True,
            expected_build_id="abc",
            running_build_id="abc",
        )

    monkeypatch.setattr(install_mcp_server, "deploy_kwin_effect", fake_deploy)
    monkeypatch.setattr(
        install_mcp_server, "install_binaries", lambda target: target / "bin" / "sky-cua-client"
    )
    monkeypatch.setattr(
        install_mcp_server,
        "write_mcp_json",
        lambda target, config: target / ".mcp.json",
    )
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "install_mcp_server.py",
            "--target-dir",
            str(tmp_path / "install"),
            "--kwin-effect",
        ],
    )

    assert install_mcp_server.main() == 0
    assert calls["build_dir"] == (tmp_path / "install").resolve() / "kwin-effect-build"


def test_install_mcp_server_kwin_effect_failure_returns_nonzero(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    def fake_deploy(**_kwargs: object) -> kwin_effect.ReloadOutcome:
        return kwin_effect.ReloadOutcome(
            converged=False,
            loaded=False,
            expected_build_id="new",
            running_build_id="old",
            effect_id="sky-cua-agent-cursor-000004",
            rollback_effect_id="sky-cua-agent-cursor-000003",
            live_load_attempted=True,
        )

    monkeypatch.setattr(install_mcp_server, "deploy_kwin_effect", fake_deploy)
    monkeypatch.setattr(
        install_mcp_server, "print_kwin_effect_deploy_outcome", lambda _outcome: None
    )
    monkeypatch.setattr(
        install_mcp_server, "install_binaries", lambda target: target / "bin" / "sky-cua-client"
    )
    monkeypatch.setattr(
        install_mcp_server,
        "write_mcp_json",
        lambda target, config: target / ".mcp.json",
    )
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "install_mcp_server.py",
            "--target-dir",
            str(tmp_path / "install"),
            "--kwin-effect",
        ],
    )

    assert install_mcp_server.main() == 1
    assert "did not converge" in capsys.readouterr().err
