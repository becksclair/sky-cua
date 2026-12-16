"""Regression checks for the installed macOS permission probes."""

import json
from pathlib import Path
from typing import Any

import pytest

from macos_qa import cua, packaging


@pytest.mark.parametrize(
    ("front", "path", "owner"),
    [
        (10, str(cua.SERVICE), "sky-service"),
        (10, "/another/app", "unknown"),
        (
            30,
            "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter",
            "system-prompt",
        ),
        (30, "/tmp/UserNotificationCenter", "unknown"),
        (40, "/tmp/fixture", "controlled-cover"),
        (0, "", "unknown"),
    ],
)
def test_focus_owner_requires_a_known_presenter(
    monkeypatch: pytest.MonkeyPatch, front: int, path: str, owner: str
) -> None:
    monkeypatch.setattr(cua, "executable", lambda _: path)
    assert cua.focus_owner(front, 20, 10, 40) == owner


@pytest.mark.parametrize("front", [20, 30])
def test_screen_only_keeps_the_failure_and_redacts_the_desktop(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    front: int,
) -> None:
    monkeypatch.setattr(cua, "EVIDENCE", tmp_path)
    monkeypatch.setattr(cua, "service_pid", lambda: 10)
    monkeypatch.setattr(
        cua, "executable", lambda pid: str(cua.SERVICE) if pid == 10 else "/private/title"
    )
    monkeypatch.setattr(
        cua,
        "fixture_rows",
        lambda: [["Sibling", "0", "Sibling original"], ["Repl", "0", "Repl original"]],
    )
    state = {
        "front": 20,
        "buttons": 0,
        "modifiers": 0,
        "pointer": [2, 4],
        "windows": [{"title": "private"}],
    }
    monkeypatch.setattr(cua, "sample", lambda: state.copy())
    monkeypatch.setattr(cua.time, "sleep", lambda _: None)

    def cell(title: str, *args: Any, **kwargs: Any) -> Any:
        if title == "Image only":
            status = {
                "confidence": "unverified",
                "reuse": "read_only",
                "causes": ["semantics_unavailable"],
            }
            return {
                "image": {"dimensions": {"width": cua.WIDTH}},
                "ax_status": "unavailable",
                "appshot": {"observation": status},
            }
        state["front"] = front
        return "PermissionRequired"

    if front != 20:
        with pytest.raises(AssertionError, match="front"):
            cua.screen_only(cell, 20, 10, steal_focus=False)
    else:
        cua.screen_only(cell, 20, 10, steal_focus=False)
    raw = (tmp_path / "permissions.jsonl").read_text()
    assert "private" not in raw and "original" not in raw
    events = [json.loads(line) for line in raw.splitlines()]
    assert events[0]["owner"] == "fixture"
    assert events[-1]["owner"] == ("fixture" if front == 20 else "unknown")
    assert events[-1]["front"] == front
    assert events[-1]["counts"] == [0, 0]
    assert events[-1]["key"] == "PermissionRequired"


def test_quit_never_retargets_or_forces_a_stalled_service(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    endpoint = tmp_path / "service.sock"
    endpoint.touch()
    sent: list[int] = []
    monkeypatch.setattr(packaging, "EVIDENCE", tmp_path)
    monkeypatch.setattr(packaging, "service_pid", lambda _: 10)
    monkeypatch.setattr(packaging, "executable", lambda _: cua.SERVICE)
    monkeypatch.setattr(packaging.os, "kill", lambda pid, sig: sent.append(sig) if sig else None)
    with pytest.raises(AssertionError):
        packaging.quit_service(endpoint, cua.SERVICE, 11)
    assert not sent
    with pytest.raises(TimeoutError):
        packaging.quit_service(endpoint, cua.SERVICE, 10, timeout=0)
    assert sent == [packaging.signal.SIGTERM]
    last = json.loads((tmp_path / "shutdown.jsonl").read_text().splitlines()[-1])
    assert last["event"] == "timeout"
    assert not last["exited"] and not last["released"]


def test_grant_mismatch_quits_only_the_installed_peer(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cua, "install", lambda: None)
    monkeypatch.setattr(cua, "restart_service", lambda: None)
    monkeypatch.setattr(cua, "RUNTIME", tmp_path)
    monkeypatch.setattr(packaging, "EVIDENCE", tmp_path)
    monkeypatch.setattr(Path, "is_socket", lambda _: True)
    monkeypatch.setattr(packaging, "service_pid", lambda _: 10)
    monkeypatch.setattr(packaging, "executable", lambda _: cua.SERVICE)
    sent: list[int] = []
    monkeypatch.setattr(packaging.os, "kill", lambda pid, sig: sent.append(pid))
    monkeypatch.setattr(packaging, "wait_for_exit", lambda *args: None)

    def wrong_grant(suite: str) -> None:
        raise PermissionError("missing grant")

    monkeypatch.setattr(cua, "start_service", wrong_grant)
    with pytest.raises(PermissionError, match="missing grant"):
        cua.run_cua("cua")
    assert sent == [10]
    monkeypatch.setattr(packaging, "executable", lambda _: tmp_path / "foreign")
    with pytest.raises(PermissionError, match="missing grant"):
        cua.run_cua("cua")
    assert sent == [10]
