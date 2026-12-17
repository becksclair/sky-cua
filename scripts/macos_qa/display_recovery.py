"""Opt-in display checks. The operator owns hardware changes and the installed service."""

from __future__ import annotations

import argparse
import base64
import hashlib
import itertools
import json
import os
import plistlib
import select
import shutil
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import (
    LAUNCHER,
    RUNTIME,
    SERVICE,
    environment,
    executable,
    install,
    restart_service,
)
from macos_qa.appshot import rpc
from macos_qa.cancellation import interrupt, response, submit
from macos_qa.delivery import Payload, control, coordinates
from macos_qa.packaging import record_archive, service_pid
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, let_sharing_notice_pass, wait_for


class Fixture:
    def __init__(self, stack: ExitStack, binary: Path, role: str):
        self.binary = binary
        # Separate bundle identities let Launch Services focus exactly one fixture.
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.bundle = root / f"{role}.app"
        contents = self.bundle / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        executable = contents / "MacOS" / role
        shutil.copy2(binary, executable)
        (contents / "Info.plist").write_bytes(
            plistlib.dumps(
                {
                    "CFBundleName": role,
                    "CFBundleExecutable": role,
                    "CFBundlePackageType": "APPL",
                    "CFBundleIdentifier": f"org.sky-cua.qa.display.{role}.{root.name}",
                }
            )
        )
        self.proc = stack.enter_context(
            subprocess.Popen([executable, role], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        )
        stack.callback(self.proc.terminate)
        self.window = self.read()["window"]

    def read(self, command: str = "sample") -> Payload:
        writer, reader = self.proc.stdin, self.proc.stdout
        assert writer and reader
        writer.write((command + "\n").encode())
        writer.flush()
        if not select.select([reader], [], [], 5)[0]:
            raise TimeoutError("AppKit sample")
        return json.loads(reader.readline())

    def place(self, x: int, y: int) -> None:
        state = self.read(f"place {x} {y}")
        if not state["active"]:
            subprocess.run(["/usr/bin/open", "-a", self.bundle], check=True, timeout=5)

        def placed() -> bool:
            sample = self.read()
            return sample["active"] and sample["frame"][:2] == [x, y]

        wait_for(placed, "active window at requested position", 4)
        # Allow WindowServer and Accessibility to catch up with the new AppKit frame.
        time.sleep(0.4)

    def hit(self, x: float, y: float) -> Payload:
        assert not self.read("session")["locked"]
        deadline = time.monotonic() + 4
        while True:
            hit = json.loads(
                subprocess.check_output([self.binary, "hit", str(x), str(y)], timeout=3)
            )
            if hit == {"pid": self.proc.pid, "role": "AXButton"}:
                break
            print(json.dumps({"step": "waiting-for-hit", "hit": hit}), flush=True)
            if time.monotonic() > deadline:
                raise TimeoutError("system-wide AX hit on the fixture button")
            time.sleep(0.2)
        state = self.read(f"hit {x} {y}")
        state["ax_hit"] = hit
        assert state.get("hit") and state["active"] and state["visible"] and not state["locked"], (
            state
        )
        assert state["window"] == self.window
        assert state["buttons"] == state["modifiers"] == 0, state
        return state


def rect(bounds: Payload) -> list[float]:
    assert bounds["space"] == "desktop_logical"
    return [bounds[key] for key in ("x", "y", "width", "height")]


def verify_layout(displays: list[Payload], screens: list[Payload]) -> None:
    """Compare the service's CoreGraphics view to the fixture's AppKit view."""
    by_id = {screen["id"]: screen for screen in screens}
    assert len(displays) == len(by_id) == len(screens) > 0
    assert {d["display_id"] for d in displays} == by_id.keys()
    for i, display in enumerate(displays):
        screen = by_id[display["display_id"]]
        assert display["index"] == i
        assert display["primary"] == (screen == screens[0])
        assert rect(display["logical_rect"]) == screen["frame"]
        assert display["scale_factor"] == screen["scale"]
        w, h = screen["frame"][2:]
        assert display["pixel_size"] == {
            "width": w * screen["scale"],
            "height": h * screen["scale"],
        }


def verify_pixels(frame: list[float], scale: float, size: list[int]) -> None:
    w, h = frame[2:]
    assert size == [w * scale, h * scale], (frame, scale, size)


def panels_match(state: Payload) -> bool:
    return sorted(state["panels"]) == sorted(s["frame"] for s in state["screens"])


class Run:
    def __init__(
        self, stack: ExitStack, client: Path, env: dict[str, str], binary: Path, output: Path
    ):
        self.output = output
        self.ids = itertools.count(100)
        self.client = stack.enter_context(
            closing(
                McpClient(
                    [str(client), "mcp"],
                    base_env={**env, "SKY_CUA_MODEL_SUPPORTS_IMAGES": "true"},
                    cwd=output,
                    gate_deploy=False,
                )
            )
        )
        self.client.initialize()
        self.displays()
        health = json.loads(
            subprocess.check_output([client, "health"], env=env, cwd=output, timeout=5)
        )
        assert health["ok"]
        self.socket = Path(health["service_socket"])
        self.pid = service_pid(self.socket)
        if env.get("SKY_BOX") == "1":
            assert executable(self.pid) == str(SERVICE)
        self.decoy = Fixture(stack, binary, "Decoy")
        self.target = Fixture(stack, binary, "Target")
        self.count = 0
        self.manual_down = 0

    def record(self, name: str, **fields: Any) -> None:
        row = {"step": name, "time": time.time(), **fields}
        with (self.output / "measurements.jsonl").open("a") as out:
            print(json.dumps(row), file=out)
        print(json.dumps(row), flush=True)

    def displays(self) -> list[Payload]:
        reply = self.client.tools_call(next(self.ids), "doctor", {})
        report = grouped_structured_result(reply)
        assert not reply.get("isError")
        assert all(
            report["readiness"][key]
            for key in ("can_capture_screen", "can_send_input", "can_build_accessibility_tree")
        ), "Missing installed service grants"
        return report["environment"]["displays"]

    def layout(self, name: str) -> list[Payload]:
        state = self.target.read()
        displays = self.displays()
        assert service_pid(self.socket) == self.pid
        verify_layout(displays, state["screens"])
        self.record(
            name,
            screens=state["screens"],
            frame=state["frame"],
            order=state["order"],
            panels=state["panels"],
            service_pid=self.pid,
        )
        return state["screens"]

    def counts(self) -> None:
        for fixture, count in ((self.target, self.count), (self.decoy, 0)):
            state = fixture.read()
            assert state["presses"] == count, state
            manual = self.manual_down if fixture is self.target else 0
            assert state["downs"] == count + manual, state

    def observe(self, screen: Payload) -> tuple[Payload, tuple[float, float]]:
        t = self.target
        before = t.read()
        assert not before["locked"] and before["active"], before
        reply = self.client.tools_call(
            next(self.ids),
            "observe",
            {"surface": "desktop", "window_id": str(t.window), "pid": t.proc.pid},
        )
        shot = grouped_structured_result(reply)
        assert not reply.get("isError"), shot.get("code")
        assert shot["window_id"] == str(t.window) and shot["surface"] == "desktop"
        app = shot["focused_app"]
        assert app["pid"] == t.proc.pid and app["window_handle"] == str(t.window)
        assert app["display"]["display_id"] == screen["id"]
        assert rect(shot["bounds"]) == before["frame"]
        (image,) = [b for b in reply["content"] if b["type"] == "image"]
        data = base64.b64decode(image["data"], validate=True)
        assert hashlib.sha256(data).hexdigest() == shot["image"]["sha256"]
        measured = json.loads(subprocess.check_output([t.binary, "measure"], input=data, timeout=5))
        width, height = measured["size"]
        assert measured["blue"], "missing target marker"
        x, y, _, h = before["frame"]
        assert before["scale"] == screen["scale"]
        verify_pixels(before["frame"], before["scale"], measured["size"])
        button = control(shot, "button", "Target")
        point, pixels = coordinates(shot["bounds"], button["bounds"], width, height)
        assert abs(point[0] - x - 220) <= 2 and abs(y + h - point[1] - 80) <= 2, point
        self.record(
            "observe",
            display=screen["id"],
            frame=before["frame"],
            scale=before["scale"],
            delivered=[width, height],
            pixel=pixels,
            point=point,
            window_id=t.window,
        )
        return {**appshot_action_fences(shot), **pixels, "operation": "click"}, point

    def click(self, screen: Payload, *, handoff: list[float] | None = None) -> None:
        self.counts()
        args, point = self.observe(screen)
        before = self.target.hit(*point)
        if handoff is not None:
            assert before["pointer"] == handoff, (
                "operator pointer moved during observation",
                handoff,
                before["pointer"],
            )
            self.counts()
        assert service_pid(self.socket) == self.pid
        reply = self.client.tools_call(next(self.ids), "desktop_pointer", args)
        result = grouped_structured_result(reply)
        assert result.get("success") and not reply.get("isError"), result.get("code")
        self.count += 1
        wait_for(lambda: self.target.read()["presses"] == self.count, "one target press", 3)
        time.sleep(0.35)
        self.counts()
        after = self.target.hit(*point)
        assert after["frame"] == before["frame"]
        accurate = all(
            abs(a - b) <= 1
            for measured in (after["down"]["event"], after["down"]["pointer"], after["pointer"])
            for a, b in zip(measured, point, strict=True)
        )
        self.record(
            "click" if accurate else "click-mismatch",
            target=self.count,
            decoy=0,
            expected=point,
            before=before["pointer"],
            down=after["down"],
            pointer=after["pointer"],
            order=after["order"],
            hit=before["ax_hit"],
        )
        assert accurate, "Unexpected click position. See click-mismatch in measurements.jsonl"
        assert result["agent_cursor"]["visible"]
        wait_for(lambda: panels_match(self.target.read()), "active overlay panels", 5)

    def stale(self, args: Payload, point: tuple[float, float]) -> None:
        # Never try a stale point until an independent decoy covers that exact location.
        self.counts()
        before = self.decoy.hit(*point)
        assert service_pid(self.socket) == self.pid
        reply = self.client.tools_call(next(self.ids), "desktop_pointer", args)
        result = grouped_structured_result(reply)
        assert reply.get("isError") and result.get("code") == "SnapshotStale", result.get("code")
        time.sleep(0.5)
        self.counts()
        assert self.decoy.hit(*point)["pointer"] == before["pointer"]
        self.record(
            "stale",
            code=result["code"],
            target=self.count,
            decoy=0,
            guarded=point,
            hit=before["ax_hit"],
        )

    def transition(self, name: str, expected: list[Payload], timeout: int) -> list[Payload]:
        frames = [s["frame"] for s in expected]
        self.cursor("show")
        wait_for(lambda: panels_match(self.target.read()), "active overlay panels", 5)
        state = self.target.read()
        marker = {
            "target_pid": self.target.proc.pid,
            "window_id": self.target.window,
            "service_pid": self.pid,
            "overlay_pid": state["overlay_pid"],
        }
        ready = self.output / f"ready-{name}"
        ready.with_suffix(".tmp").write_text(json.dumps(marker))
        ready.with_suffix(".tmp").replace(ready.with_suffix(".json"))
        ready.touch()
        self.record(ready.name, **marker)
        started = refresh = time.monotonic()
        while len(self.target.read()["screens"]) != len(expected):
            now = time.monotonic()
            if now - started > timeout:
                raise TimeoutError(name)
            if now - refresh >= 5:
                # The overlay idles out after 15s. Keep it visible without sending input.
                self.cursor("show")
                refresh = now
            time.sleep(0.2)

        def settled() -> bool:
            sample = self.target.read()
            return (
                [s["frame"] for s in sample["screens"]] == frames
                and panels_match(sample)
                and [rect(d["logical_rect"]) for d in self.displays()] == frames
            )

        wait_for(settled, f"service, arrangement and panels after {name}", 8)
        time.sleep(0.5)
        assert panels_match(self.target.read())
        return self.layout(name)

    def cursor(self, operation: str) -> None:
        assert service_pid(self.socket) == self.pid
        current = rpc(self.socket, "agent_cursor_status").get("state")
        if not current or current.get("window_handle") != str(self.target.window):
            assert operation == "hide", "lost cursor ownership"
            return
        reply = rpc(self.socket, operation + "_agent_cursor")
        assert reply["state"]["visible"] == (operation == "show")

    def exercise(self, phase: str, timeout: int) -> None:
        screens = self.layout("start")
        primary = screens[0]
        if phase in ("guest", "manual-lock"):
            assert len(screens) == 1
            other, x, y = primary, 100, 440
        else:
            assert len(screens) == 2
            other = screens[1]
            left, top, width, _ = other["frame"]
            assert left < 0 and left + width == 0
            if phase == "mixed":
                assert primary["scale"] != other["scale"]
            x, y = -480, top + 150

        self.decoy.place(500, 440)
        self.target.place(100, 150)
        if phase in ("guest", "manual-lock"):
            # Discard the first capture's fences.
            self.observe(primary)
            let_sharing_notice_pass()
            self.counts()
            self.record("first-capture", active=self.target.read()["active"], target=0, decoy=0)
            self.target.place(100, 150)
        self.click(primary)
        self.target.place(x, y)
        wait_for(lambda: self.target.read()["scale"] == other["scale"], "backing scale", 4)
        self.click(other)
        if phase == "mixed":
            return

        stale, point = self.observe(other)
        if phase == "hotplug":
            assert self.transition("disconnect", [primary], timeout) == [primary]
            self.target.place(100, 150)
            restored = self.transition("reconnect", screens, timeout)
            assert restored[0] == primary and restored[1]["frame"] == other["frame"]
            other = restored[1]

        self.target.place(100, 150)
        self.decoy.place(x, y)
        self.stale(stale, point)
        self.target.place(100, 150)
        self.click(primary)
        self.decoy.place(500, 440)
        self.target.place(x, y)
        wait_for(lambda: self.target.read()["scale"] == other["scale"], "restored scale", 4)
        self.click(other)


def run(
    client: Path, env: dict[str, str], binary: Path, output: Path, phase: str, timeout: int
) -> None:
    with ExitStack() as stack:
        test = Run(stack, client, env, binary, output)
        try:
            test.exercise(phase, timeout)
            if phase in ("guest", "manual-lock"):
                primary = test.layout("before-cancel")[0]
                cancel_before_lock(test, CONTROL / "service.log", primary)
                if phase == "manual-lock":
                    manual_return(test, primary)
                else:
                    test.click(primary)
        finally:
            test.cursor("hide")
        wait_for(lambda: not test.target.read()["panels"], "no stranded panels", 5)
        test.counts()
        test.record("complete", phase=phase, target=test.count, decoy=0, panels=[])


def cancel_before_lock(test: Run, log: Path, primary: Payload) -> None:
    # Observe a slow, exact window on a separate connection. The installed
    # daemon records admission before it waits for the serialized desktop lane.
    args, point = test.observe(primary)
    test.target.hit(*point)
    marker = CONTROL / "waiting"
    test.decoy.read(f"delay {marker}")
    with ThreadPoolExecutor(max_workers=1) as pool:
        busy = pool.submit(
            rpc,
            test.socket,
            "appshot_capture",
            request_id="delay",
            target={"pid": test.decoy.proc.pid, "window_id": str(test.decoy.window)},
        )
        wait_for(marker.is_file, "fixture entered AX getter", 5)
        offset = log.stat().st_size
        submit(test.client, args, "desktop_pointer", operation="click", x=args["x"], y=args["y"])
        wait_for(
            lambda: b"MCP input waiting for desktop lane" in log.read_bytes()[offset:],
            "queued click",
            2,
        )
        assert not busy.done()
        interrupt(test.client, "cancel")
        outcome = response(test.client)
        assert outcome["code"] == "Cancelled"
        assert busy.result()["type"] == "appshot_capture"
    time.sleep(0.5)
    test.counts()
    test.record("queued-click", code=outcome["code"], target=test.count, decoy=0)


def wait_for_handoff(test: Run) -> list[float]:
    """Wait for one sampled second of quiet before the first post-unlock observation."""
    pointer: list[float] = []
    started = previous = time.monotonic()

    def still() -> bool:
        nonlocal pointer, started, previous
        state = test.target.read()
        assert not state["locked"] and state["active"], "lost the unlocked target"
        assert not state["buttons"] and not state["modifiers"], "input held after Continue"
        now = time.monotonic()
        if state["pointer"] != pointer or now - previous > 0.25:
            pointer = state["pointer"]
            started = now
        previous = now
        return now - started >= 1

    wait_for(still, "still pointer after Continue", 15)
    test.record("handoff", pointer=pointer, still_ms=round((previous - started) * 1000))
    return pointer


def manual_return(test: Run, primary: Payload) -> None:
    # A human controls the guest until Continue. Never request a display
    # capture, send a lock command, enter credentials or dispatch input here.
    test.cursor("hide")
    test.record("ready-lock")
    t = test.target
    wait_for(lambda: t.read("session")["locked"], "manual guest lock", 300)
    reply = rpc(
        test.socket,
        "appshot_capture",
        request_id="locked-fixture",
        target={"pid": t.proc.pid, "window_id": str(t.window)},
        flags={"include_ax_text": False},
    )
    assert t.read("session")["locked"]
    if reply["type"] == "appshot_capture":
        result = reply["result"]
        assert result["capture_scope"] == "window" and result["application"]["pid"] == t.proc.pid
        assert result["application"]["window_id"] == str(t.window)
    else:
        assert reply["type"] == "error" and reply["code"]
    test.record("locked", fixture_capture=reply.get("code", "available"), input="withheld")
    wait_for(lambda: not t.read("session")["locked"], "manual guest unlock", 300)
    test.counts()
    wait_for(lambda: t.read()["active"], "active target after unlock", 10)
    x, y, _, h = t.read("resume")["frame"]
    assert t.hit(x + 72, y + h - 163)["blue"]
    test.record("ready-continue")
    wait_for(lambda: t.read("session") == {"locked": False, "continued": True}, "Continue", 120)
    # The operator's one click is on Continue, never the counter.
    state = t.read()
    assert state["downs"] == test.count + 1 and state["presses"] == test.count
    test.manual_down = 1
    test.counts()
    test.click(primary, handoff=wait_for_handoff(test))


def guest(*, manual_lock: bool) -> None:
    assert os.environ.get("SKY_BOX") == "1"
    record_archive()
    install()
    restart_service()
    env = {
        **environment(),
        "SKY_BOX": "1",
        "RUST_LOG": "info,sky_cua_service::daemon::desktop=debug",
    }
    with (
        (CONTROL / "service.log").open("wb") as log,
        subprocess.Popen(
            [SERVICE, "daemon"], env=env, cwd=RUNTIME, stdout=log, stderr=subprocess.STDOUT
        ) as daemon,
    ):
        try:
            wait_for((RUNTIME / "service.sock").is_socket, "installed guest service")
            assert service_pid(RUNTIME / "service.sock") == daemon.pid
            run(
                LAUNCHER,
                env,
                BUILD / "DisplayRecovery",
                EVIDENCE,
                "manual-lock" if manual_lock else "guest",
                0,
            )
        finally:
            daemon.terminate()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--phase", choices=("mixed", "hotplug"), required=True)
    parser.add_argument("--client", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--timeout", type=int, default=300)
    args = parser.parse_args()
    if not __debug__ or not args.client.is_absolute() or not 1 <= args.timeout <= 1200:
        parser.error("Use assertions, absolute client path and timeout from 1 to 1200 seconds")
    output = args.output.resolve()
    output.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory() as work:
        binary = Path(work) / "DisplayRecovery"
        subprocess.run(
            [
                "xcrun",
                "swiftc",
                "-target",
                "arm64-apple-macosx14.0",
                Path(__file__).with_name("DisplayRecovery.swift"),
                "-o",
                binary,
            ],
            check=True,
            timeout=90,
        )
        run(args.client, dict(os.environ), binary, output, args.phase, args.timeout)


if __name__ == "__main__":
    main()
