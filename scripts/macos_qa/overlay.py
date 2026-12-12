"""Overlay stacking checks: the agent cursor's panels against a target window
with a sheet, an attached child, a sibling, and an unrelated cover.

The host runs with a shim that records every panel ordering request, and a
separate process samples the window server's order, so neither count comes
from the code under test.
"""

from __future__ import annotations

import json
import os
import socket
import time
from collections import Counter
from contextlib import ExitStack
from pathlib import Path
from typing import Any

from macos_qa.probes import BUILD, CONTROL, EVIDENCE, process, wait_for

HOST = "sky-cua-overlay-host"
# How long each phase runs, and how long it may take to settle first.
PHASE_S = 2.0
SETTLE_S = 0.6


def lines(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.startswith("{")]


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


def phase_report(
    name: str,
    started: float,
    ended: float,
    orders: list[dict[str, Any]],
    calls: list[Any],
    names: dict[int, str],
) -> dict[str, Any]:
    settled = started + SETTLE_S
    samples = [labelled(s["order"], names) for s in orders if settled <= s["time"] < ended]
    return {
        "phase": name,
        "order_calls": sum(1 for c in calls if started <= c["time"] < ended),
        "order_calls_after_settle": sum(1 for c in calls if settled <= c["time"] < ended),
        "samples": len(samples),
        "orders": {" > ".join(k): v for k, v in Counter(samples).items()},
    }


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

        env = dict(
            os.environ,
            DYLD_INSERT_LIBRARIES=str(BUILD / "OrderTrace.dylib"),
            SKY_CUA_QA_ORDER_TRACE=str(trace),
        )
        stack.enter_context(
            process("overlay-host", [str(BUILD / HOST), "serve", "--socket", str(sock)], env=env)
        )
        wait_for(sock.is_socket, "overlay host socket")
        target = created["Target"]
        show = request(
            sock,
            {
                "kind": "show",
                "state": {
                    "visible": True,
                    "sequence": 1,
                    "updated_at_ms": 0,
                    "native_point": {"x": 500, "y": 400, "coordinate_space": "desktop_logical"},
                    "window_handle": str(target),
                },
            },
        )
        assert show["ok"], show
        # The show orders the panels in, so an empty trace means the shim missed it.
        wait_for(lambda: bool(lines(trace)), "the trace recorded the show's ordering")
        # The phases count re-orders, so the show's own ordering (and any panel
        # rebuild it starts) must be over first.
        wait_for(lambda: time.time() - lines(trace)[-1]["time"] > 1, "the show settled")

        def run(name: str, role: str, command: str | None, expected: str) -> None:
            started = time.time()
            if command:
                (CONTROL / role).write_text(command)
                wait_for(lambda: not (CONTROL / role).exists(), f"{role} took {command}")
            time.sleep(PHASE_S)
            names = {created[k]: k for k in created}
            for event in lines(target_log):
                if "sheet" in event:
                    names[event["sheet"]] = "sheet"
                    names[event["child"]] = "child"
            phase = phase_report(name, started, time.time(), lines(watch), lines(trace), names)
            phase["expected"] = expected
            phases.append(phase)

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
        request(sock, {"kind": "shutdown"})

    (EVIDENCE / "overlay-stacking.json").write_text(json.dumps(phases, indent=2))
    for phase in phases:
        print(json.dumps(phase), flush=True)
    for phase in phases:
        # Settled: one order, the expected one, and no re-ordering to hold it.
        orders = list(phase["orders"])
        assert len(orders) == 1 and phase["expected"] in orders[0], phase
        assert phase["order_calls_after_settle"] == 0, phase
    # Raising the target over the panels is a real order change: they restack.
    assert phases[-1]["order_calls"] >= 1, phases[-1]
