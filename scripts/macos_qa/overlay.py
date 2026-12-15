"""Overlay stacking checks: the agent cursor's panels against a target window
with a sheet, an attached child, a sibling, and an unrelated cover.

The host runs with a shim that records every panel ordering request, and a
separate process samples the window server's order, so neither count comes
from the code under test.
"""

from __future__ import annotations

import json
import os
import platform
import socket
import subprocess
import time
from collections import Counter
from contextlib import ExitStack
from pathlib import Path
from typing import Any

from live_desktop_smoke import appshot_action_fences
from macos_qa.delivery import control, daemon, save, window_state
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, process, sample, wait_for

HOST = "sky-cua-overlay-host"
# How long each phase runs, and how long it may take to settle first.
PHASE_S = 0.9
SETTLE_S = 0.6


def lines(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    return [
        json.loads(line)
        for line in path.read_text().splitlines()
        if line.startswith("{") and line.endswith("}")
    ]


def request(path: Path, message: dict[str, Any]) -> dict[str, Any]:
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(str(path))
        client.sendall(json.dumps({"version": 3, **message}).encode() + b"\n")
        reply = client.makefile().readline()
    return json.loads(reply)


def labelled(order: list[dict[str, Any]], names: dict[int, str]) -> tuple[str, ...]:
    """The front-to-back order of the windows the check knows, by name. The
    host's panels all read as `panel`."""
    out: list[str] = []
    for window in order:
        name = "panel" if window["owner"] == HOST else names.get(window["id"])
        if name and (not out or out[-1] != name):
            out.append(name)
    return tuple(out)


def command(role: str, action: str) -> None:
    marker = CONTROL / role
    pending = marker.with_suffix(".tmp")
    pending.write_text(action)
    pending.replace(marker)
    wait_for(lambda: not marker.exists(), f"{role} took {action}")


def activate_cover(pid: int) -> None:
    command("Cover", "activate")
    wait_for(lambda: sample()["front"] == pid, "cover activation")


def menu_action(target: int, cover: int, watch: Path) -> None:
    with daemon() as desktop:
        shot = desktop.observe(target)
        button = control(shot, "button", "Show menu")
        activate_cover(cover)
        before = sample()
        assert before["front"] == cover
        started = time.time()
        result = desktop.call(
            "desktop_pointer",
            operation="click",
            **appshot_action_fences(shot),
            element_index=button["element_index"],
        )
        cursor = result["agent_cursor"]
        assert cursor["window_handle"] == str(target) and cursor["visible"]
        point = cursor["native_point"]
        time.sleep(1)
        opened = sample()
        save("menu-open", opened)
        window = window_state(opened, target)
        assert window["title"] == "Menu opened"
        menu = next(w for w in opened["windows"] if w["pid"] == window["pid"] and w["layer"] == 101)
        bounds = menu["bounds"]
        for axis, extent in (("X", "Width"), ("Y", "Height")):
            assert bounds[axis] <= point[axis.lower()] < bounds[axis] + bounds[extent]
        names = {target: "Target", menu["id"]: "menu"}
        assert labelled(opened["windows"], names) == ("menu", "panel", "Target")
        time.sleep(3)
        after = sample()
        assert all(w["id"] != menu["id"] for w in after["windows"])
        trace = [s for s in lines(watch) if s["time"] >= started]
        assert trace and all(
            s["front"] == cover and s["pointer"] == before["pointer"] for s in trace
        )
        assert after["front"] == cover and after["pointer"] == before["pointer"]


def show(sock: Path, window: int, x: int = 500, kind: str = "show") -> None:
    reply = request(
        sock,
        {
            "kind": kind,
            "state": {
                "visible": True,
                "sequence": 1,
                "updated_at_ms": 0,
                "native_point": {"x": x, "y": 520, "coordinate_space": "desktop_logical"},
                "window_handle": str(window),
            },
        },
    )
    assert reply["ok"], reply


def visual_check(target: int, cover: int, sock: Path) -> None:
    # Only the debug host opts in to shareable panels. The normal host
    # below runs separately, with its own order trace and capture barrier.
    env = dict(os.environ, SKY_CUA_OVERLAY_CAPTURE_EXCLUSION="off")
    with process("visual-host", [str(BUILD / HOST), "serve", "--socket", str(sock)], env=env):
        wait_for(sock.is_socket, "visual socket")
        assert not request(sock, {"kind": "ping"})["capabilities"]["capture_exclusion"]
        activate_cover(cover)
        for phase in ("clipped", "exposed"):
            if phase == "exposed":
                command("Cover", "aside")
            for visible in (False, True):
                if visible:
                    show(sock, target, 337)
                else:
                    assert request(sock, {"kind": "hide", "sequence": 2})["applied_sequence"] == 2
                time.sleep(0.7)
                name = phase if visible else phase + "-hidden"
                subprocess.run(
                    ["screencapture", "-x", "-R280,470,120,100", str(EVIDENCE / f"{name}.png")],
                    check=True,
                    timeout=5,
                )
        request(sock, {"kind": "shutdown"})
    pixels = subprocess.check_output(
        [BUILD / "OverlayFixture", "pixels", EVIDENCE], text=True, timeout=5
    )
    clipped, exposed = map(json.loads, pixels.splitlines())
    save("overlay-pixels", [clipped, exposed])
    assert clipped["left"] == 0 and clipped["right"] > 5, clipped
    assert min(exposed["left"], exposed["right"]) > 5, exposed


def stacking() -> None:
    trace = EVIDENCE / "overlay-order-calls.jsonl"
    watch = EVIDENCE / "overlay-window-order.jsonl"
    sock = Path("/tmp") / f"sky-cua-qa-overlay-{os.getpid()}.sock"
    fixture = str(BUILD / "OverlayFixture")
    phases: list[dict[str, Any]] = []
    with ExitStack() as stack:
        stack.enter_context(process("overlay-watch", [fixture, "watch", str(watch)]))
        stack.enter_context(process("overlay-target", [fixture, "Target", str(CONTROL)]))
        target_log = EVIDENCE / "overlay-target.log"
        wait_for(lambda: len(lines(target_log)) >= 2, "target windows")
        created = {e["created"]: e["window"] for e in lines(target_log) if "created" in e}
        stack.enter_context(process("overlay-cover", [fixture, "Cover", str(CONTROL)]))
        wait_for(
            lambda: any("created" in e for e in lines(EVIDENCE / "overlay-cover.log")), "cover"
        )
        created["Cover"] = lines(EVIDENCE / "overlay-cover.log")[0]["window"]

        target = created["Target"]
        cover = lines(EVIDENCE / "overlay-cover.log")[0]["pid"]
        owner = lines(target_log)[0]["pid"]
        menu_action(target, cover, watch)
        visual_check(target, cover, sock.with_suffix(".visual.sock"))
        activate_cover(cover)
        env = dict(
            os.environ,
            DYLD_INSERT_LIBRARIES=str(BUILD / "OrderTrace.dylib"),
            SKY_CUA_QA_ORDER_TRACE=str(trace),
        )

        stack.enter_context(
            process("overlay-host", [str(BUILD / HOST), "serve", "--socket", str(sock)], env=env)
        )
        wait_for(sock.is_socket, "overlay host socket")

        before = sample()
        normal = request(sock, {"kind": "ping"})["capabilities"]
        save("overlay-normal", normal)
        assert normal["capture_exclusion"] == (int(platform.mac_ver()[0].split(".")[0]) >= 27)
        show(sock, target)
        # The show orders the panels in, so an empty trace means the shim missed it.
        wait_for(lambda: bool(lines(trace)), "the trace recorded the show's ordering")
        # The phases count re-orders, so the show's own ordering (and any panel
        # rebuild it starts) must be over first.
        wait_for(lambda: time.time() - lines(trace)[-1]["time"] > 1, "the show settled")

        front = cover
        sibling = created["Sibling"]
        positions = {target: 500, sibling: 850, created["Cover"]: 280}

        def arrived() -> bool:
            status = request(sock, {"kind": "ping"})
            motion = status.get("motion")
            point = status["state"]["native_point"]
            return bool(
                motion
                and motion["settled"]
                and all(abs(motion[k] - point[k]) < 1 for k in ("x", "y"))
            )

        def run(
            name: str, role: str, action: str | None, expected: str, window: int | None = None
        ) -> None:
            started = time.time()
            if action:
                command(role, action)
            reply_ms = None
            if window is not None:
                sent = time.monotonic()
                kind = "set_cursor" if name == "switch-minimized" else "show"
                show(sock, window, positions[window], kind)
                reply_ms = round((time.monotonic() - sent) * 1000)
                assert reply_ms < (500 if expected == "absent" else 2000), (name, reply_ms)
                if expected == "absent" or name == "valid-sibling":
                    # A long absence must not exhaust the first valid target's
                    # wait. Allow the same glide time as the arrival check below.
                    wait = {"sequence": 1, "condition": "motion_settled", "timeout_ms": 3000}
                    reply = request(sock, {"kind": "wait_for_arrival", "arrival_wait": wait})
                    if expected == "absent":
                        assert reply["arrival_wait"]["outcome"] == "unavailable", reply
                        assert time.monotonic() - sent < 0.5, name
                    else:
                        assert reply["arrival_wait"]["outcome"] == "arrived", reply
            # Include AppKit's own animation in the transition budget.
            settle = 1.5 if action in {"minimize", "restore", "fullscreen"} else SETTLE_S
            time.sleep(settle + PHASE_S)
            # Glide duration depends on distance. Its separate deadline must
            # never extend the window ordering budget.
            if expected != "absent":
                wait_for(arrived, f"cursor arrival in {name}", seconds=3)
            ended = time.time()
            names = {v: k for k, v in created.items()}
            for event in lines(target_log):
                if "sheet" in event:
                    names[event["sheet"]] = "sheet"
                    names[event["child"]] = "child"
            ticks = [s for s in lines(watch) if started <= s["time"] < ended]
            calls = [c for c in lines(trace) if started <= c["time"] < ended]
            settled = [s for s in ticks if s["time"] >= started + settle]
            orders = Counter(" > ".join(labelled(s["order"], names)) for s in settled)
            phase = {
                "phase": name,
                "reply_ms": reply_ms,
                "orders": dict(orders),
                "expected": expected,
                "order_calls": len(calls),
                "order_calls_after_settle": sum(c["time"] >= started + settle for c in calls),
                "foreground": sorted({s["front"] for s in ticks}),
            }
            phases.append(phase)
            save("overlay-stacking", phases)
            print(json.dumps(phase), flush=True)
            assert len(settled) >= 5 and len(orders) == 1, phase
            assert phase["order_calls_after_settle"] == 0, phase
            assert all(s["pointer"] == before["pointer"] for s in ticks), phase
            if name == "fullscreen":
                assert set(phase["foreground"]) <= {cover, owner}, phase
            else:
                assert phase["foreground"] == [front], phase
            order = next(iter(orders))
            if expected == "absent":
                assert "panel" not in order and names[window or target] not in order, phase
                if window is not None:
                    assert all(c["mode"] == 0 for c in calls), phase
            else:
                assert expected in order, phase
            if name in {"fullscreen", "other-space", "switch-fullscreen", "show-other-space"}:
                for tick in settled:
                    bounds = next(w["bounds"] for w in tick["order"] if w["id"] == target)
                    assert (bounds["Width"], bounds["Height"]) == (1440, 900), bounds
                    assert tick["front"] == owner
                    assert "Sibling" not in order and "Cover" not in order
            if name == "target-raised":
                assert any(c["relative_to"] == target for c in calls), phase

        # Each phase names the run of windows its settled order must contain.
        run("shown", "Target", None, "panel > Target")
        run("cover-raised", "Cover", "front", "Cover > panel > Target")
        run("sheet", "Target", "sheet", "panel > sheet > Target")
        run("sheet-target-raised", "Target", "target", "panel > sheet > Target")
        run("endsheet", "Target", "endsheet", "panel > Target")
        run("child", "Target", "child", "panel > child > Target")
        run("unchild", "Target", "unchild", "panel > Target")
        run("sibling-raised", "Target", "sibling", "Sibling > panel > Target")
        run("target-raised", "Target", "target", "panel > Target")
        assert request(sock, {"kind": "hide", "sequence": 3})["applied_sequence"] == 3
        run("minimized", "Target", "minimize", "absent")
        run("show-minimized", "Target", None, "absent", target)
        run("restored", "Target", "restore", "panel > Target")
        run("minimize-visible", "Target", "minimize", "absent")
        run("valid-sibling", "Target", None, "panel > Sibling", sibling)
        run("switch-minimized", "Target", None, "absent", target)
        run("restored-again", "Target", "restore", "panel > Target")
        run("fullscreen", "Target", "fullscreen", "panel > Target")
        front = owner
        run("other-space", "Target", None, "absent", sibling)
        run("switch-fullscreen", "Target", None, "panel > Target", target)
        assert request(sock, {"kind": "hide"})["ok"]
        run("show-other-space", "Target", None, "absent", created["Cover"])
        run("desktop", "Target", "fullscreen", "panel > Cover")
        run("switch-target", "Target", None, "panel > Target", target)
        run("closed", "Target", "close", "absent")
        assert request(sock, {"kind": "hide"})["ok"]
        run("show-closed", "Target", None, "absent", target)
        run("recover", "Target", None, "panel > Sibling", sibling)
        request(sock, {"kind": "shutdown"})
