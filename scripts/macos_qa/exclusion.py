"""Cursor pixels in captures taken by the installed service and overlay.

The guest measures the captures and the window list. `scanout.py` measures the
display from outside the guest, and its `verify` step gives the verdict: this
suite alone cannot show that the cursor was presented while a capture ran.
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import platform
import subprocess
import time
from collections.abc import Callable
from contextlib import ExitStack, closing
from pathlib import Path
from typing import Any

from _plugin_bundle import DARWIN_ARM64
from live_desktop_smoke import appshot_action_fences
from macos_qa.app_launch import (
    INSTALL,
    RUNTIME,
    SERVICE,
    environment,
    executable,
    install,
    installed_client,
    restart_service,
    service_pid,
)
from macos_qa.appshot import rpc
from macos_qa.delivery import Desktop, control, save
from macos_qa.overlay import HOST, lines, request, show
from macos_qa.probes import BUILD, EVIDENCE, process, wait_for
from macos_qa.scanout import CURSOR, REPEATS, expected, measure

FIXTURE = str(BUILD / "ExclusionFixture")
OVERLAY = INSTALL / "bin/runtimes" / DARWIN_ARM64 / HOST
# The service hides an idle overlay after 15 s.
IDLE_S = 25

Payload = dict[str, Any]


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Stage:
    def __init__(self, desktop: Desktop, window: int, pid: int, watch: Path):
        self.desktop, self.window, self.pid, self.watch = desktop, window, pid, watch
        self.shots: list[Payload] = []

    def panels(self, since: float, until: float) -> list[bool]:
        """Whether each sample had the panel, and only it, directly over the stage.

        The Dock keeps a transparent window over the whole display, so higher
        levels are left to the presented frames, which show any real cover.
        """
        found = []
        for row in lines(self.watch):
            if not since <= row["time"] <= until:
                continue
            normal = [w for w in row["windows"] if w["layer"] == 0 or w["owner"] == HOST]
            ids = [w["id"] for w in normal]
            over = normal[: ids.index(self.window)]
            assert all(w["owner"] == HOST and w["layer"] == 0 for w in over), row
            assert len(over) <= 1, row
            found.append(bool(over))
        return found

    def bracket(self, started: float, ended: float) -> tuple[float, float]:
        """The samples just outside a capture, which can be shorter than their interval."""

        def times() -> list[float]:
            return [row["time"] for row in lines(self.watch)]

        wait_for(lambda: times()[-1] > ended, "a window sample after the capture")
        found = times()
        return max(t for t in found if t < started), min(t for t in found if t > ended)

    def display(self) -> tuple[Path, str]:
        shot = self.desktop.call("capture_desktop")
        capture = shot["capture"]
        return Path(capture["inspection_image_path"]), capture["backend"]

    def appshot(self) -> tuple[Path, str]:
        target = {"pid": self.pid, "window_id": str(self.window)}
        reply = rpc(
            RUNTIME / "service.sock",
            "appshot_capture",
            request_id=f"exclusion-{len(self.shots)}",
            target=target,
            flags={"include_ax_text": False},
        )
        assert reply["type"] == "appshot_capture", reply
        result = reply["result"]
        assert result["capture_scope"] == "window"
        return Path(result["image"]["path"]), result["capture_backend"]

    def take(self, name: str, cursor: str) -> None:
        capture: Callable[[], tuple[Path, str]] = getattr(self, name)
        started = time.time()
        path, backend = capture()
        ended = time.time()
        # The verdict also needs the frames just after the reply, so leave the
        # overlay alone until they have been presented.
        time.sleep(0.2)
        crop = json.loads(subprocess.check_output([FIXTURE, "crop", path], timeout=10))
        path.unlink()
        panels = self.panels(*self.bracket(started, ended))
        row = {
            "capture": name,
            "cursor": cursor,
            "backend": backend,
            "size": [crop["width"], crop["height"]],
            "started": started,
            "ended": ended,
            "panel_samples": len(panels),
            "panel_present": sum(panels),
            **measure(base64.b64decode(crop["rgb"])),
        }
        self.shots.append(row)
        print(json.dumps(row), flush=True)
        assert row["tick"] is not None, "the capture does not show the stage"
        if cursor == "off":
            assert not any(panels), row
        elif cursor != "barrier":
            assert all(panels), row
        # The barrier can hide the panel for less time than passes between two
        # window samples. `verify` requires the presented frames to show it.

    def series(self, cursor: str) -> None:
        for _ in range(REPEATS):
            for name in ("display", "appshot"):
                self.take(name, cursor)


def settled(endpoint: Path) -> bool:
    try:
        reply = request(endpoint, {"kind": "ping"})
    except (FileNotFoundError, ConnectionRefusedError):
        return False  # Input can finish before the overlay has started.
    motion = reply.get("motion")
    return bool(
        motion
        and motion["settled"]
        and all(abs(motion[k] - v) < 1.5 for k, v in zip("xy", CURSOR, strict=True))
    )


def installed_desktop(stack: ExitStack) -> Desktop:
    # Match the cancellation suite's installed daemon. An auto-launched app
    # can have different permissions from the Sky Box fixture process.
    env = {**environment(), "SKY_CUA_SCREENSHOT_CURSOR": "off"}
    peer = stack.enter_context(process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME))
    wait_for((RUNTIME / "service.sock").is_socket, "installed service socket")
    desktop = Desktop(stack.enter_context(closing(installed_client(env))), env)
    assert service_pid() == peer and executable(peer) == str(SERVICE)
    return desktop


def exclusion() -> None:
    install()
    restart_service()
    watch = EVIDENCE / "exclusion-windows.jsonl"
    report: Payload = {
        "os": platform.mac_ver()[0],
        "build": subprocess.check_output(["sw_vers", "-buildVersion"], text=True).strip(),
        "archive": json.loads((EVIDENCE / "archive.json").read_text()),
        "service_sha256": digest(SERVICE),
        "overlay_sha256": digest(OVERLAY),
    }
    manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
    for name, binary in (("service", SERVICE), ("overlay", OVERLAY)):
        assert report[f"{name}_sha256"] == manifest["sha256"][str(binary.relative_to(INSTALL))]
    with ExitStack() as stack:
        stack.callback(restart_service)
        stack.enter_context(process("exclusion-stage", [FIXTURE, "stage"]))
        stage_log = EVIDENCE / "exclusion-stage.log"
        wait_for(lambda: bool(lines(stage_log)), "the stage window")
        created = lines(stage_log)[0]
        stack.enter_context(process("exclusion-watch", [FIXTURE, "watch", str(watch)]))
        desktop = installed_desktop(stack)
        readiness = desktop.call("doctor")["readiness"]
        report["grants"] = {
            k: readiness[k]
            for k in ("can_build_accessibility_tree", "can_capture_screen", "can_send_input")
        }
        stage = Stage(desktop, created["window"], created["pid"], watch)
        report["scale"] = created["scale"]
        stack.callback(lambda: save("exclusion", {**report, "shots": stage.shots}))
        time.sleep(1)

        stage.series("off")

        # Place the cursor as an agent would. The press draws nothing.
        shot = desktop.observe(stage.window)
        anchor = control(shot, "button", "Anchor")
        result = desktop.call(
            "desktop_pointer",
            operation="click",
            **appshot_action_fences(shot),
            element_index=anchor["element_index"],
        )
        assert result["agent_cursor"]["visible"], result["agent_cursor"]
        wait_for(lambda: any("pressed" in row for row in lines(stage_log)), "anchor press")
        endpoint = RUNTIME / "agent-cursor.sock"
        wait_for(lambda: settled(endpoint), "the cursor settled on the stage")
        hello = request(endpoint, {"kind": "ping"})
        report["capabilities"] = hello["capabilities"]
        excluded = hello["capabilities"]["capture_exclusion"]
        assert excluded == (int(report["os"].split(".")[0]) >= 27)
        # Let the press feedback end, so only the resting cursor is measured.
        time.sleep(1)
        stage.series("on" if excluded else "barrier")
        assert settled(endpoint)

        def hidden() -> bool:
            recent = stage.panels(time.time() - 0.5, time.time())
            return bool(recent) and not any(recent)

        wait_for(hidden, "the idle overlay hid", IDLE_S)
        stage.series("off")

        # The same binary and the same capture path, but with panels that
        # captures may include. Only this shows that the detector works.
        sock = Path("/tmp") / f"sky-cua-exclusion-{os.getpid()}.sock"
        shareable = {**os.environ, "SKY_CUA_OVERLAY_CAPTURE_EXCLUSION": "off"}
        command = [str(OVERLAY), "serve", "--socket", str(sock)]
        stack.enter_context(process("exclusion-shareable", command, env=shareable))
        wait_for(sock.is_socket, "the shareable host's socket")
        assert not request(sock, {"kind": "ping"})["capabilities"]["capture_exclusion"]
        show(sock, stage.window, CURSOR[0])
        wait_for(lambda: settled(sock), "the shareable cursor settled")
        time.sleep(1)
        for _ in range(REPEATS):
            stage.take("display", "shareable")
        # A window capture holds one window's own pixels, so even a shareable
        # panel is absent. Its clean captures say nothing about exclusion.
        stage.take("appshot", "shareable")
        assert request(sock, {"kind": "hide", "sequence": 2})["applied_sequence"] == 2
        wait_for(hidden, "the shareable overlay hid")
        stage.series("off")
        request(sock, {"kind": "shutdown"})

    for row in stage.shots:
        assert expected(row), row
    print("Captures measured. Run scanout.py verify for the verdict.", flush=True)
