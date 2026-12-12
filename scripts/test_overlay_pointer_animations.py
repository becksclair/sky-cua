"""Device-free scenarios and capture routing for the overlay pointer harness."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
from pathlib import Path
from unittest.mock import Mock

import pytest

import overlay_pointer_animations as opa

WIDTH = 1440
HEIGHT = 3120


def _in_bounds(moves: list[opa.Move]) -> bool:
    return all(0.0 <= x <= WIDTH and 0.0 <= y <= HEIGHT for move in moves for x, y in move.points)


def test_corner_moves_are_taps_in_bounds_with_center_last() -> None:
    moves = opa.corner_moves(WIDTH, HEIGHT)
    assert len(moves) == 5
    assert all(move.kind == "tap" and len(move.points) == 1 for move in moves)
    assert _in_bounds(moves)
    assert moves[-1].points[0] == (WIDTH / 2.0, HEIGHT / 2.0)


def test_fan_moves_alternate_ring_and_center() -> None:
    moves = opa.fan_moves(WIDTH, HEIGHT, count=8)
    assert len(moves) == 16  # ring tap + return-to-center, per spoke
    assert _in_bounds(moves)
    # Every other move returns to the centre.
    centers = moves[1::2]
    assert all(move.points[0] == (WIDTH / 2.0, HEIGHT / 2.0) for move in centers)


def test_swipe_moves_have_two_points() -> None:
    moves = opa.swipe_moves(WIDTH, HEIGHT)
    assert moves and all(move.kind == "swipe" and len(move.points) == 2 for move in moves)
    assert _in_bounds(moves)


def test_redirect_moves_fire_faster_than_a_glide_settles() -> None:
    moves = opa.redirect_moves(WIDTH, HEIGHT)
    assert _in_bounds(moves)
    # The whole point is rapid retargeting: the dwell is well under a glide.
    assert all(move.pause_s < 0.5 for move in moves)


def test_moves_for_concatenates_selected_scenarios() -> None:
    combined = opa.moves_for(["corners", "swipes"], WIDTH, HEIGHT)
    assert len(combined) == len(opa.corner_moves(WIDTH, HEIGHT)) + len(
        opa.swipe_moves(WIDTH, HEIGHT)
    )


def test_recording_seconds_covers_moves_with_lead_and_tail() -> None:
    moves = opa.corner_moves(WIDTH, HEIGHT)
    seconds = opa.recording_seconds(moves)
    assert seconds >= sum(move.pause_s for move in moves)
    assert 3 <= seconds <= 180


def test_options_default_scenarios() -> None:
    parser = opa.build_parser()
    opts = opa.options_from_args(parser.parse_args(["--serial", "dev:1", "--device-id", "direct"]))
    assert opts.scenarios == ["corners", "redirect", "swipes"]
    assert opts.serial == "dev:1"
    assert opts.device_id == "direct"


def test_skip_build_rejects_apk_older_than_overlay(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    src = tmp_path / "app/src/main"
    src.mkdir(parents=True)
    (src / "Overlay.kt").touch()
    apk = tmp_path / "debug.apk"
    apk.touch()
    os.utime(apk, (1, 1))
    monkeypatch.setattr(opa, "COMPANION_DIR", tmp_path)
    monkeypatch.setattr(opa, "COMPANION_APK", apk)
    monkeypatch.setattr(opa, "capture", lambda opts: pytest.fail("unexpected capture"))
    with pytest.raises(SystemExit, match="--skip-build"):
        opa.main(["--serial", "fixture", "--device-id", "direct", "--skip-build"])


def test_skip_build_requires_matching_installed_apk(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    apk = tmp_path / "debug.apk"
    monkeypatch.setattr(opa, "COMPANION_DIR", tmp_path)
    monkeypatch.setattr(opa, "COMPANION_APK", apk)
    with pytest.raises(SystemExit, match="No local APK"):
        opa.verify_installed_apk("fixture")

    apk.write_bytes(b"fixture")
    installed = "package:/data/app/debug build/base.apk"
    digest = hashlib.sha256(apk.read_bytes()).hexdigest()

    def run(args: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        if args == ["adb", "connect", "fixture"]:
            return subprocess.CompletedProcess(args, 0)
        assert args[:4] == ["adb", "-s", "fixture", "shell"]
        if args[4] == "pm path com.skycua.phonecompanion":
            return subprocess.CompletedProcess(args, 0, stdout=installed)
        assert args[4] == "sha256sum '/data/app/debug build/base.apk'"
        return subprocess.CompletedProcess(args, 0, stdout=digest)

    monkeypatch.setattr(subprocess, "run", run)
    opa.verify_installed_apk("fixture")
    for reply in ("", "0" * 64):
        digest = reply
        with pytest.raises(SystemExit, match="digest"):
            opa.verify_installed_apk("fixture")
    for paths in ("", "package:/a.apk\npackage:/b.apk"):
        installed = paths
        with pytest.raises(SystemExit, match="single installed"):
            opa.verify_installed_apk("fixture")


def test_recording_requires_artifact_and_accepted_input(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    opts = opa.Options("fixture", ["redirect"], "direct", skip_build=True, out_dir=tmp_path)
    mp4 = tmp_path / "clip.mp4"
    monkeypatch.setattr(opa, "make_contact_sheet", lambda *args, **kwargs: [])
    mp4.touch()
    with pytest.raises(SystemExit, match="empty"):
        opa.record_evidence(opts, mp4, attempted=2, rejected=0)
    mp4.write_bytes(b"fixture")
    with pytest.raises(SystemExit, match="no accepted"):
        opa.record_evidence(opts, mp4, attempted=2, rejected=2)
    receipt = tmp_path / "recording.json"
    assert json.loads(receipt.read_text())["rejected_dispatches"] == 2

    opa.record_evidence(opts, mp4, attempted=2, rejected=1)
    assert json.loads(receipt.read_text()) == {
        "activity": opa.GRID_ACTIVITY,
        "apk_rebuilt": False,
        "attempted_dispatches": 2,
        "contact_sheets": [],
        "daemon_rebuilt": False,
        "recording": "clip.mp4",
        "rejected_dispatches": 1,
        "scenarios": ["redirect"],
        "serial": "fixture",
    }


def test_capture_routes_gestures_to_grid_on_direct_device(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    opts = opa.Options("recorder", ["corners", "swipes"], "direct", out_dir=tmp_path)
    monkeypatch.setattr(opa, "RELEASE_DAEMON", Path(__file__))
    monkeypatch.setattr(opa, "ISOLATED_SOCKET", str(tmp_path / "test.sock"))
    clock = Mock()
    clock.monotonic.return_value = 0
    monkeypatch.setattr(opa, "time", clock)
    monkeypatch.setattr(opa, "make_contact_sheet", lambda *args, **kwargs: [])
    recorder = Mock()
    monkeypatch.setattr(subprocess, "Popen", recorder)
    client = Mock()
    monkeypatch.setattr(opa, "McpClient", lambda *args, **kwargs: client)

    def adb(serial: str, args: list[str], **kwargs: object) -> int:
        assert serial == "recorder"
        if args[0] == "pull":
            Path(args[-1]).write_bytes(b"fixture")
        return 0

    monkeypatch.setattr(opa, "_adb", adb)
    capture = {"device_id": "direct", "package_name": "com.skycua.phonecompanion"}
    gestures: list[str] = []
    appshots = iter(["initial", "refresh", "wrong-app"])

    def call(_id: int, name: str, args: dict[str, object]) -> dict[str, object]:
        if name == "phone_connection" and args["operation"] == "connect":
            assert args == {"operation": "connect", "device_id": "direct"}
            return {"structuredContent": {"session_id": "session"}}
        assert args["session_id"] == "session"
        if name == "observe":
            return {
                "structuredContent": {"appshot": {"appshot_id": next(appshots), "capture": capture}}
            }
        if name == "capture_screen":
            return {
                "structuredContent": {
                    "phone_snapshot_id": "snapshot",
                    "device_size": {"width": WIDTH, "height": HEIGHT},
                    "cursor_capabilities": {"phone_native_overlay": True},
                }
            }
        if name == "phone_pointer":
            assert args["use_device_coordinates"] is True
            assert args["appshot_id"] == ("refresh" if gestures else "initial")
            clock.monotonic.return_value = 20
            gestures.append(str(args["operation"]))
            return {"structuredContent": {"backend": "adb" if len(gestures) == 1 else "companion"}}
        assert name == "phone_connection" and args["operation"] == "disconnect"
        return {}

    client.tools_call.side_effect = call
    assert opa.capture(opts) == 0
    assert recorder.call_args.args[0][:5] == ["adb", "-s", "recorder", "shell", "screenrecord"]
    assert gestures == ["tap"] * 5 + ["swipe"] * 2
    assert json.loads((tmp_path / "recording.json").read_text())["rejected_dispatches"] == 1
    capture["package_name"] = "other"
    with pytest.raises(SystemExit, match="foreground"):
        opa.capture(opts)
    assert len(gestures) == 7
