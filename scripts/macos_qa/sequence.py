"""Installed guest client for bounded, verified AX presses. No model or host input."""

from __future__ import annotations

import hashlib
import itertools
import json
import random
import re
import shutil
import socket
import threading
import time
from collections.abc import Iterator
from contextlib import closing, contextmanager

from effect_trace import now
from macos_qa import presence
from macos_qa.app_launch import INSTALL, SERVICE, install, restart_service
from macos_qa.appshot import rpc
from macos_qa.delivery import Payload, control, coordinates, save
from macos_qa.effects import Driver, driver, ledger
from macos_qa.overlay import HOST
from macos_qa.panel_recovery import Child
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    bring_forward,
    fixture,
    sample,
    wait_for,
)

CASES = {
    "Keypad": ["3", "1", "4", "2"],
    "Reading List": ["Beloved", "Dune", "Persuasion", "Middlemarch"],
}
ROUTES = ["sequence", "single", "point"]
FAULTS = [
    "foreign",
    "removed",
    "duplicate",
    "branch",
    "echo",
    "replace",
    "move",
    "unplug",
    "cancel",
    "disconnect",
    "lost-reply",
    "late",
]
# Warm trials per route for each kind of run. Both run every fault case once.
REPETITIONS = {"fast": 5, "benchmark": 100}
COUNTER = itertools.count()
MS = 1_000_000


def schedule(repetitions: int, rng: random.Random) -> list[tuple[int, str]]:
    """One application's trials in order. Pair -1 is a fault case and pair 0 the cold set."""
    tasks = [(-1, "covered"), *((0, route) for route in ROUTES)]
    for pair in range(1, repetitions + 1):
        tasks.extend((pair, route) for route in rng.sample(ROUTES, 3))
    # Cancellation deliberately withdraws cursor feedback. Keep the
    # positive cohort contiguous, then inject cancellation and loss.
    return [*tasks, *((-1, case) for case in FAULTS), (-1, "sheet")]


def expected(app: str) -> list[str]:
    names = CASES[app]
    return [
        app + ("".join(names[: i + 1]) if app == "Keypad" else " - " + name)
        for i, name in enumerate(names)
    ]


def check_hits(app: str, owner: int, hits: list[Payload], count: int) -> None:
    want = list(zip(CASES[app], expected(app), strict=True))[:count]
    assert [(h["window"], h["key"], h["title"]) for h in hits] == [
        (owner, k, t) for k, t in want
    ], hits
    last = 0
    for hit in hits:
        assert last < hit["callback"] <= hit["ns"]
        last = hit["ns"]


def final_record(app: str, final_observation: int) -> Payload:
    prior = ledger()
    if app == "Keypad":
        return prior
    command = CONTROL / app.replace(" ", "")
    pending = command.with_suffix(".pending")
    pending.write_text("inspect-order")
    pending.replace(command)
    wait_for(lambda: not command.exists(), "final accessible order")
    record = ledger()
    assert record["clock"] > final_observation
    assert record["hits"] == prior["hits"]
    assert record["documentOrder"] == prior["documentOrder"]
    return record


def check_order(app: str, record: Payload) -> None:
    order = list("1234") if app == "Keypad" else ["Dune", "Middlemarch", "Persuasion", "Beloved"]
    for hit, name in zip(record["hits"], CASES[app], strict=True):
        if app == "Keypad":
            order = order[1:] + order[:1]
        else:
            assert hit["selected"] == [name]
        assert hit["order"] == order
    assert record.get("order") == order
    assert record.get("documentOrder") == order


def check_receipt(reply: Payload, stop: str, count: int, possible: int) -> None:
    receipt = reply["receipt"]
    assert reply["type"] == "mac_sequence" and receipt["stop"] == stop, reply
    assert receipt["last_possible_write"] == (possible or None), reply
    assert receipt["skipped"] == list(range(possible + 1, 5)), reply
    assert [v["id"] for v in receipt["verified"]] == list(range(1, count + 1)), reply
    revision = 0
    for step in receipt["verified"]:
        effect = step["effect"]
        assert effect["possible_write"] and effect["outcome"] == "verified"
        assert effect["reads"] > 0 and effect["revision"] > revision
        revision = effect["revision"]
    assert receipt["revision"] == (revision or None)


def stopped_gates(log: str) -> list[str]:
    """Why the service stopped each sequence, from its own log."""
    plain = re.sub(r"\x1b\[[0-9;]*m", "", log)
    stops = [line for line in plain.splitlines() if "macOS sequence stopped" in line]
    return [next(w for w in line.split() if w.startswith("gate=")) for line in stops]


@contextmanager
def unplugged_after_second(row: Payload) -> Iterator[None]:
    """Remove a second display while the second press reads its effect back.

    The window, its application and every control stay the same. Only the
    per-step observation check can stop the third press.
    """
    gate, resume = CONTROL / "gate", CONTROL / "resume"
    resume.unlink(missing_ok=True)
    with closing(
        Child([str(BUILD / "VirtualDisplay"), "1"], EVIDENCE / "sequence-display.log")
    ) as second:
        second.ask("attach", seconds=30)
        wait_for(lambda: sample()["displays"] == 2, "second display")

        def unplug() -> None:
            wait_for(gate.exists, "second readback", 8)
            start = now()
            second.ask("detach")
            wait_for(lambda: sample()["displays"] == 1, "display removal", 5)
            row["unplug_ms"] = (now() - start) / MS
            resume.touch()

        worker = threading.Thread(target=unplug)
        worker.start()
        try:
            yield
        finally:
            worker.join()
            resume.unlink(missing_ok=True)


def evidence(label: str, row: Payload) -> None:
    with (EVIDENCE / (label + ".jsonl")).open("a") as out:
        print(json.dumps(row), file=out)


class Trial:
    def __init__(self, app: str, pid: int, client: Driver):
        self.app = app
        self.client = client
        self.endpoint = client.endpoint
        self.window = {"pid": pid, "window_id": str(client.owner)}

    def observe(self) -> Payload:
        name = f"seq-{next(COUNTER)}"
        context = {"session_id": "sequence", "turn_id": name}
        response = rpc(
            self.endpoint,
            "mac_appshot",
            target=self.window,
            request_id=name,
            context=context,
            frontmost=False,
            flags={"include_ax_text": True},
        )
        assert "result" in response, response
        result = response["result"]
        shot = result["appshot"]
        assert shot["window_id"] == self.window["window_id"]
        return result

    def plan(self, result: Payload) -> Payload:
        shot = result["appshot"]
        names = CASES[self.app]
        elements = shot["semantic_projection"]
        return {
            "context": {
                "session_id": "sequence",
                "turn_id": f"run-{next(COUNTER)}",
                "appshot_id": shot["appshot_id"],
            },
            "plan": {
                "window": self.window,
                "snapshot_id": shot["action_snapshot"]["snapshot_id"],
                "deadline_unix_ms": time.time_ns() // MS + 4000,
                "background_only": False,
                "reversible_presses": names,
                "steps": [
                    {
                        "id": i + 1,
                        "element_index": control(elements, "button", name)["element_index"],
                        "effect": {"kind": "window_title", "expected": title},
                    }
                    for i, (name, title) in enumerate(zip(names, expected(self.app), strict=True))
                ],
            },
        }

    def point(self, result: Payload, name: str) -> Payload:
        shot = result["appshot"]
        node = control(shot["semantic_projection"], "button", name)
        size = result["image"]["dimensions"]
        return coordinates(shot["bounds"], node["bounds"], size["width"], size["height"])[1]

    def record_panel(self, row: Payload, key: str) -> None:
        state = rpc(self.endpoint, "agent_cursor_status")
        view = sample()
        row[key] = view
        row["cursor_" + key] = state
        assert (
            state["state"]["visible"]
            and state["state"]["window_handle"] == self.window["window_id"]
        )
        assert any(
            w["owner"] == HOST
            and w["alpha"] > 0
            and w["bounds"]["Width"] > 0
            and w["bounds"]["Height"] > 0
            for w in view["windows"]
        ), view
        assert view["front"] == self.window["pid"]

    def single(self, args: Payload, call: Payload, op: Payload, **extra: object) -> Payload:
        request = {
            "context": {**args["context"], "turn_id": f"single-{next(COUNTER)}"},
            "window": self.window,
            "snapshot_id": args["plan"]["snapshot_id"],
            "operation": op,
            "post_action_sleep_ms": 0,
            **extra,
        }
        call["request"] = request
        call["start"] = now()
        reply = rpc(self.endpoint, "mac_action", **request)
        call["returned"] = now()
        call["reply"] = reply
        assert reply["type"] == "mac_action" and reply["outcome"]["success"], reply
        assert reply["snapshot_id"] == request["snapshot_id"]
        assert all(reply[k] == request["context"][k] for k in ("session_id", "turn_id"))
        return reply

    def cursor(self) -> None:
        before = sample()
        initial = self.observe()
        shot = initial["appshot"]
        size = initial["image"]["dimensions"]
        node = control(shot["semantic_projection"], "button", CASES[self.app][0])
        (x, y), _ = coordinates(shot["bounds"], node["bounds"], size["width"], size["height"])
        rpc(
            self.endpoint,
            "set_agent_cursor",
            state={
                "visible": True,
                "sequence": 1,
                "updated_at_ms": 0,
                "window_handle": str(self.client.owner),
                "native_point": {"x": x, "y": y, "coordinate_space": "desktop_logical"},
            },
        )
        wait_for(
            lambda: any(w["owner"] == HOST and w["alpha"] > 0 for w in sample()["windows"]),
            "guest cursor panel",
        )
        state = rpc(self.endpoint, "agent_cursor_status")
        after = sample()
        save(self.app + "-cursor", {"before": before, "after": after, "status": state})
        assert state["state"]["visible"] and not ledger()["hits"]
        assert before["pointer"] == after["pointer"]
        assert after["buttons"] == after["modifiers"] == 0
        # First use can surface a system reminder. Do not interact with it.
        # Establish fresh focus and a fresh observation before any action.
        bring_forward(self.app.replace(" ", ""), int(self.window["pid"]))
        armed = sample()
        assert armed["front"] == self.window["pid"]
        assert any(w["owner"] == HOST and w["alpha"] > 0 for w in armed["windows"])
        save(self.app + "-armed", armed)

    def run(self, row: Payload) -> None:
        route = row["route"]
        start = row["start"] = now()
        initial = self.observe()
        row["initial"] = initial["appshot"]["title"]
        if not row["pair"]:
            if self.app == "Reading List":
                assert row["initial_labels"]["hasLink"], "stock window lost AXTitleUIElement"
            row["initial_elements"] = initial["appshot"]["semantic_projection"]["elements"]
        assert row["initial"] == self.app
        observed = row["observed"] = now()
        args = self.plan(initial)
        row["request"] = args
        row["indices"] = [s["element_index"] for s in args["plan"]["steps"]]
        points = [self.point(initial, n) for n in CASES[self.app]] if route == "point" else []
        row["planned"] = now()
        row["calls"] = []
        if route == "sequence":
            reply = rpc(self.endpoint, "mac_sequence", **args)
            row["returned"] = now()
            row["reply"] = reply
            check_receipt(reply, "complete", 4, 4)
            # Admission, the checks between presses and the reply belong to no step.
            steps = sum(step["elapsed_us"] for step in reply["receipt"]["verified"])
            row["outside_steps_us"] = (row["returned"] - row["planned"]) // 1000 - steps
            assert row["outside_steps_us"] >= 0
            assert reply["snapshot_id"] == args["plan"]["snapshot_id"]
            assert all(reply[k] == args["context"][k] for k in ("session_id", "turn_id"))
        else:
            for i in range(4):
                if i and route == "single":
                    args = self.plan(self.observe())
                step = args["plan"]["steps"][i]
                call: Payload = {
                    "index": step["element_index"],
                    "name": CASES[self.app][i],
                    "live_indices": [s["element_index"] for s in args["plan"]["steps"]],
                }
                row["calls"].append(call)
                if route == "single":
                    reply = self.single(
                        args,
                        call,
                        {"kind": "press", "element_index": step["element_index"]},
                        effect=step["effect"],
                    )
                    assert reply["effect"]["outcome"] == "verified", reply
                else:
                    self.single(args, call, dict(kind="click", **points[i]))
                while len(ledger()["hits"]) <= i and now() - call["returned"] < 500 * MS:
                    time.sleep(0.001)
                check_hits(self.app, self.client.owner, ledger()["hits"], i + 1)
                call["verified"] = now()
            row["returned"] = row["calls"][-1]["returned"]
            if self.app == "Keypad" and route == "single":
                assert row["indices"] != [c["index"] for c in row["calls"]]
        hits = ledger()["hits"]
        check_hits(self.app, self.client.owner, hits, 4)
        row["verified"] = now()
        assert observed <= hits[0]["callback"]
        end = self.observe()
        row["final_observation"] = now()
        row["final"] = end["appshot"]["title"]
        assert row["final"] == expected(self.app)[-1]
        assert ledger()["hits"] == hits
        row["miss"] = row["verified"] - start >= 1000 * MS
        if not row["pair"]:
            for stage, result in [("initial", initial), ("final", end)]:
                shutil.copyfile(
                    result["image"]["path"], EVIDENCE / f"{self.app}-{route}-{stage}.webp"
                )
                save(f"{self.app}-{route}-{stage}", result)

    def interrupted(self, case: str, args: Payload) -> Payload | None:
        with socket.socket(socket.AF_UNIX) as stream:
            stream.settimeout(8)
            stream.connect(str(self.endpoint))
            stream.sendall(json.dumps({"type": "mac_sequence", **args}).encode() + b"\n")
            if case == "lost-reply":
                assert stream.recv(1) == b"{"
                return None
            wait_for((CONTROL / "gate").exists, case, 3)
            if case == "disconnect":
                return None
            rpc(
                self.endpoint,
                "cancel_turn",
                session_id="sequence",
                turn_id=args["context"]["turn_id"],
                reason="stop",
            )
            return json.loads(stream.makefile().readline())

    def unplug(self, row: Payload) -> None:
        log = EVIDENCE / "visible.log"
        before = len(log.read_text())
        with unplugged_after_second(row):
            self.fault("unplug", row)
        assert row["unplug_ms"] < 750, "the display left after the readback was released"
        row["gates"] = stopped_gates(log.read_text()[before:])
        # The first is the live stop. The second is the refused replay.
        assert row["gates"] == ['gate="observation_lost"', 'gate="owner"'], row["gates"]

    def fault(self, case: str, row: Payload) -> None:
        result = self.observe()
        args = self.plan(result)
        if case == "foreign":
            args["context"]["session_id"] = "other"
        if case == "late":
            args["plan"]["deadline_unix_ms"] = time.time_ns() // MS + 900
        if case == "covered":
            args["plan"]["background_only"] = True
            presence.record("before", self.client.peer, [])
            row["cursor_before"] = rpc(self.endpoint, "agent_cursor_status")
            row["before"] = sample()
            assert (
                next(
                    w["id"]
                    for w in row["before"]["windows"]
                    if w["pid"] == self.window["pid"] and w["layer"] == 0
                )
                != self.client.owner
            )
        if case in {"disconnect", "cancel", "lost-reply"}:
            reply = self.interrupted(case, args)
        else:
            reply = rpc(self.endpoint, "mac_sequence", **args)
        row["request"] = args
        row["reply"] = reply
        row["at_return"] = ledger()
        if case == "covered":
            presence.record("after", self.client.peer, [])
            row["cursor_after"] = rpc(self.endpoint, "agent_cursor_status")
            assert row["cursor_after"].get("state") == row["cursor_before"].get("state")
            after = sample()
            assert (
                after["pointer"] == row["before"]["pointer"]
                and after["front"] == row["before"]["front"]
            )
        if case in {"foreign", "covered"}:
            assert reply is not None
            check_receipt(reply, "refused", 0, 0)
            count = 0
        else:
            if case == "late":
                assert reply is not None
                check_receipt(reply, "unknown", 0, 1)
                assert not row["at_return"]["hits"]
            elif case == "sheet":
                assert reply is not None
                check_receipt(reply, "unknown", 1, 2)
            elif reply:
                check_receipt(reply, "cancelled" if case == "cancel" else "refused", 2, 2)
            row["replay"] = rpc(self.endpoint, "mac_sequence", **args)
            if case == "disconnect" and row["replay"]["type"] == "error":
                assert row["replay"]["code"] == "SKY_CUA_DUPLICATE_ACTIVE_TURN"
            else:
                check_receipt(row["replay"], "deadline" if case == "late" else "refused", 0, 0)
            if case == "move":
                row["moved"] = (CONTROL / "gate").exists()
                assert row["moved"]
            if case == "late":
                args = {
                    **args,
                    "plan": {**args["plan"], "deadline_unix_ms": time.time_ns() // MS + 3000},
                }
                row["renewed"] = rpc(self.endpoint, "mac_sequence", **args)
                check_receipt(row["renewed"], "refused", 0, 0)
                wait_for(lambda: len(ledger()["hits"]) == 1, "late effect", 3)
            count = {"late": 1, "lost-reply": 4}.get(case, 2)
        time.sleep(0.3)
        if case in {"disconnect", "lost-reply"}:
            row["drained_replay"] = rpc(self.endpoint, "mac_sequence", **args)
            check_receipt(row["drained_replay"], "refused", 0, 0)
        check_hits(self.app, self.client.owner, ledger()["hits"], count)
        assert (
            self.observe()["appshot"]["action_snapshot"]["snapshot_id"]
            != args["plan"]["snapshot_id"]
        )


def run_sequence(repetitions: int, *, stages: bool) -> None:
    install()
    restart_service()
    manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
    assert (
        hashlib.sha256(SERVICE.read_bytes()).hexdigest()
        == manifest["sha256"][str(SERVICE.relative_to(INSTALL))]
    )
    rng = random.Random(177)
    for app in CASES:
        role = app.replace(" ", "")
        with fixture(role, binary=role) as pid:
            bring_forward(role, pid)
            with driver("visible", pid, stages, title=app) as client:
                test = Trial(app, pid, client)
                test.cursor()
                for pair, route in schedule(repetitions, rng):
                    (CONTROL / "gate").unlink(missing_ok=True)
                    mode = "pause" if route in {"disconnect", "cancel"} else route
                    bring_forward(role, pid, mode)
                    row: Payload = {
                        "app": app,
                        "route": route,
                        "pair": pair,
                        "owner": client.owner,
                        "pid": pid,
                        "names": CASES[app],
                        "stages": stages,
                        "initial_labels": ledger()["initialLabels"],
                        "ok": False,
                    }
                    try:
                        if pair < 0:
                            row["before"] = sample()
                            if route == "unplug":
                                test.unplug(row)
                            else:
                                test.fault(route, row)
                        else:
                            test.record_panel(row, "before")
                            test.run(row)
                            test.record_panel(row, "after")
                        if pair < 0:
                            row["after"] = sample()
                        assert row["after"]["buttons"] == row["after"]["modifiers"] == 0
                        if route != "point":
                            assert row["before"]["pointer"] == row["after"]["pointer"]
                        if pair >= 0:
                            row["ledger"] = final_record(app, row["final_observation"])
                            check_order(app, row["ledger"])
                        row["ok"] = True
                    finally:
                        if "ledger" not in row:
                            row["ledger"] = ledger()
                        row["ended"] = now()
                        evidence("trials", row)
                        if not row["ok"] and stages and (CONTROL / "visible.jsonl").is_file():
                            shutil.copyfile(
                                CONTROL / "visible.jsonl", EVIDENCE / f"{role}-native.jsonl"
                            )
                        if not row["ok"] and route == "sequence":
                            # An independent fresh read after the failed trial.
                            save(app + "-stopped", test.observe())
                        print(app, pair, route, row["ok"], flush=True)
            if stages:
                (CONTROL / "visible.jsonl").replace(EVIDENCE / f"{role}-native.jsonl")
