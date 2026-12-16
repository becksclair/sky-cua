"""Installed guest client for bounded, verified AX presses. No model or host input."""

from __future__ import annotations

import hashlib
import itertools
import json
import random
import shutil
import socket
import time

from effect_trace import now
from macos_qa import presence
from macos_qa.app_launch import INSTALL, SERVICE, install, restart_service
from macos_qa.appshot import rpc
from macos_qa.delivery import Payload, control, coordinates, save
from macos_qa.effects import Driver, driver, ledger
from macos_qa.overlay import HOST
from macos_qa.probes import CONTROL, EVIDENCE, bring_forward, fixture, sample, wait_for

CASES = {
    "Keypad": ["3", "1", "4", "2"],
    "Reading List": ["Beloved", "Dune", "Persuasion", "Middlemarch"],
}
COUNTER = itertools.count()
MS = 1_000_000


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

    def single(self, args: Payload, op: Payload, **extra: object) -> Payload:
        reply = rpc(
            self.endpoint,
            "mac_action",
            context={**args["context"], "turn_id": f"single-{next(COUNTER)}"},
            window=self.window,
            snapshot_id=args["plan"]["snapshot_id"],
            operation=op,
            post_action_sleep_ms=0,
            **extra,
        )
        assert reply["type"] == "mac_action" and reply["outcome"]["success"], reply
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
        assert after["front"] == self.window["pid"] and after["buttons"] == after["modifiers"] == 0

    def run(self, row: Payload) -> None:
        route = row["route"]
        start = row["start"] = now()
        initial = self.observe()
        observed = row["observed"] = now()
        args = self.plan(initial)
        row["indices"] = [s["element_index"] for s in args["plan"]["steps"]]
        points = [self.point(initial, n) for n in CASES[self.app]] if route == "point" else []
        row["planned"] = now()
        row["calls"] = []
        if route == "sequence":
            reply = rpc(self.endpoint, "mac_sequence", **args)
            row["returned"] = now()
            row["reply"] = reply
            check_receipt(reply, "complete", 4, 4)
        else:
            for i in range(4):
                if i and route == "single":
                    args = self.plan(self.observe())
                step = args["plan"]["steps"][i]
                call = {"start": now(), "index": step["element_index"]}
                row["calls"].append(call)
                if route == "single":
                    reply = self.single(
                        args,
                        {"kind": "press", "element_index": step["element_index"]},
                        effect=step["effect"],
                    )
                    assert reply["effect"]["outcome"] == "verified", reply
                else:
                    self.single(args, dict(kind="click", **points[i]))
                call["returned"] = now()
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
        assert end["appshot"]["title"] == expected(self.app)[-1]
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

    def fault(self, case: str, row: Payload) -> None:
        result = self.observe()
        args = self.plan(result)
        if case == "foreign":
            args["context"]["session_id"] = "other"
        if case == "late":
            args["plan"]["deadline_unix_ms"] = time.time_ns() // MS + 900
        if case == "covered":
            args["plan"]["background_only"] = True
            self.client.desktop.call("session_presence", operation="release")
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
        row["reply"] = reply
        row["at_return"] = ledger()
        if case == "covered":
            presence.record("after", self.client.peer, [])
            assert rpc(self.endpoint, "agent_cursor_status").get("state") == row[
                "cursor_before"
            ].get("state")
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
            check_receipt(row["replay"], "deadline" if case == "late" else "refused", 0, 0)
            if case == "late":
                args["plan"]["deadline_unix_ms"] = time.time_ns() // MS + 3000
                check_receipt(rpc(self.endpoint, "mac_sequence", **args), "refused", 0, 0)
                wait_for(lambda: len(ledger()["hits"]) == 1, "late effect", 3)
            count = {"late": 1, "lost-reply": 4}.get(case, 2)
        time.sleep(0.3)
        check_hits(self.app, self.client.owner, ledger()["hits"], count)
        assert (
            self.observe()["appshot"]["action_snapshot"]["snapshot_id"]
            != args["plan"]["snapshot_id"]
        )


def run_sequence(repetitions: int) -> None:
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
            with driver("visible", pid, False, title=app) as client:
                test = Trial(app, pid, client)
                test.cursor()
                cases = [
                    "foreign",
                    "covered",
                    "removed",
                    "duplicate",
                    "branch",
                    "replace",
                    "cancel",
                    "disconnect",
                    "lost-reply",
                    "late",
                    "sheet",
                ]
                tasks = [(0, r) for r in ["sequence", "single", "point"]]
                tasks.extend((-1, c) for c in cases if c != "sheet")
                for pair in range(1, repetitions + 1):
                    tasks.extend((pair, r) for r in rng.sample(["sequence", "single", "point"], 3))
                tasks.append((-1, "sheet"))
                for pair, route in tasks:
                    (CONTROL / "gate").unlink(missing_ok=True)
                    mode = "pause" if route in {"disconnect", "cancel"} else route
                    bring_forward(role, pid, mode)
                    row = {
                        "app": app,
                        "route": route,
                        "pair": pair,
                        "owner": client.owner,
                        "before": sample(),
                        "ok": False,
                    }
                    try:
                        if pair < 0:
                            test.fault(route, row)
                        else:
                            test.run(row)
                        row["after"] = sample()
                        assert row["after"]["buttons"] == row["after"]["modifiers"] == 0
                        if route != "point":
                            assert row["before"]["pointer"] == row["after"]["pointer"]
                        row["ok"] = True
                    finally:
                        row["ledger"] = ledger()
                        row["ended"] = now()
                        evidence("trials", row)
                        print(app, pair, route, row["ok"], flush=True)
