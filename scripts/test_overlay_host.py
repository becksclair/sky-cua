"""Tests for the shared overlay-host helpers.

Focus: the socket-scoped leftover-host matcher, whose whole point is to never
match a service-owned host on a different socket (a live operator session).
"""

from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
from pathlib import Path
from unittest.mock import Mock

import pytest

import _overlay_host

HARNESS_SOCK = "/tmp/sky-cua-overlay-motion.sock"
SERVICE_SOCK = "/run/user/1000/sky-cua/agent-cursor.sock"


def _host_argv(socket_path: str) -> list[str]:
    return ["sky-cua-overlay-host", "serve", "--socket", socket_path]


def test_matches_host_on_our_socket() -> None:
    assert _overlay_host.host_argv_matches_socket(
        "sky-cua-overlay", _host_argv(HARNESS_SOCK), HARNESS_SOCK
    )


def test_does_not_match_service_host_on_a_different_socket() -> None:
    # The safety property: a running operator service host on the canonical
    # socket must NEVER be matched when we scope to our private socket.
    assert not _overlay_host.host_argv_matches_socket(
        "sky-cua-overlay", _host_argv(SERVICE_SOCK), HARNESS_SOCK
    )


def test_does_not_match_wrong_comm() -> None:
    # A python harness or shell whose command line mentions the socket is not
    # an overlay host and must never be signalled.
    assert not _overlay_host.host_argv_matches_socket(
        "python3",
        ["python3", "overlay_motion_animations.py", "--socket", HARNESS_SOCK],
        HARNESS_SOCK,
    )


def test_does_not_match_without_serve_subcommand() -> None:
    assert not _overlay_host.host_argv_matches_socket(
        "sky-cua-overlay", ["sky-cua-overlay-host", "--socket", HARNESS_SOCK], HARNESS_SOCK
    )


def test_does_not_match_dangling_socket_flag() -> None:
    assert not _overlay_host.host_argv_matches_socket(
        "sky-cua-overlay", ["sky-cua-overlay-host", "serve", "--socket"], HARNESS_SOCK
    )


def test_does_not_match_socket_as_bare_token() -> None:
    # The path present but not as the value of --socket (e.g. a different flag)
    # does not match — only an exact --socket <path> pair does.
    assert not _overlay_host.host_argv_matches_socket(
        "sky-cua-overlay", ["sky-cua-overlay-host", "serve", "--log", HARNESS_SOCK], HARNESS_SOCK
    )


def test_terminate_scans_proc_and_signals_only_matching(monkeypatch, tmp_path: Path) -> None:
    # Build a fake /proc with three pids: our host, a service host on a
    # different socket, and a python harness. Only the first must be signalled.
    proc = tmp_path / "proc"
    layout = {
        "101": ("sky-cua-overlay", _host_argv(HARNESS_SOCK)),
        "202": ("sky-cua-overlay", _host_argv(SERVICE_SOCK)),
        "303": ("python3", ["python3", "overlay_motion_animations.py"]),
        "not-a-pid": ("junk", ["junk"]),
    }
    for name, (comm, argv) in layout.items():
        d = proc / name
        d.mkdir(parents=True)
        (d / "comm").write_text(comm + "\n", encoding="utf-8")
        (d / "cmdline").write_bytes(b"\0".join(a.encode() for a in argv) + b"\0")

    monkeypatch.setattr(
        _overlay_host, "Path", lambda p="/proc": proc if str(p) == "/proc" else Path(p)
    )
    killed: list[int] = []
    monkeypatch.setattr(_overlay_host.os, "kill", lambda pid, sig: killed.append(pid))
    monkeypatch.setattr(_overlay_host.os, "getpid", lambda: 999)

    signalled = _overlay_host.terminate_leftover_hosts(Path(HARNESS_SOCK))

    assert signalled == [101]
    assert killed == [101]


def test_debug_capture_rejects_stale_binary_and_shared_socket(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = Path(__file__).parents[1] / ".agents/skills/agent-cursor-debug/capture.py"
    spec = importlib.util.spec_from_file_location("capture_debug", path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    monkeypatch.setattr(sys, "argv", ["capture.py"])
    monkeypatch.setattr(sys, "path", sys.path.copy())
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    service = tmp_path / "sky-cua-service"
    host = tmp_path / "sky-cua-overlay-host"
    service.touch(mode=0o755)
    host.touch(mode=0o755)
    monkeypatch.setattr(module, "REPO", tmp_path)
    monkeypatch.setattr(module, "ART", tmp_path / "sky-cua")
    monkeypatch.setattr(module, "SERVICE_BIN", service)
    monkeypatch.setattr(module, "OVERLAY_HOST_BIN", host)
    monkeypatch.setattr(module, "connectable", lambda: False)

    def fail(message: str) -> None:
        raise ValueError(message)

    monkeypatch.setattr(module, "fail", fail)
    (tmp_path / "Cargo.toml").write_text("[workspace]")
    os.utime(host, (1, 1))
    service.touch()
    build = Mock(return_value=subprocess.CompletedProcess([], 1))
    monkeypatch.setattr(subprocess, "run", build)
    with pytest.raises(ValueError, match="rebuild"):
        module.main()

    # Cargo can confirm a fresh host without relinking it on a service-only change.
    build.return_value = subprocess.CompletedProcess([], 0)
    with pytest.raises(ValueError, match="unused private"):
        module.main()
    assert build.call_args.kwargs["cwd"] == tmp_path
    command = build.call_args.args[0]
    assert command[:3] == ["cargo", "build", "--release"]
    assert command[command.index("--target-dir") + 1] == str(tmp_path / "target")
    assert command[-4:] == ["-p", service.name, "-p", host.name]
