"""One real action per fresh snapshot, with an independent AppKit ledger."""

import hashlib
import json
import time

from effect_trace import Row, Trace, now
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import INSTALL, SERVICE, install, restart_service
from macos_qa.delivery import control
from macos_qa.effects import WORDS, Driver, command, driver, ledger
from macos_qa.overlay import HOST, lines, show
from macos_qa.packaging import service_pid
from macos_qa.probes import CONTROL, EVIDENCE, bring_forward, fixture, sample, wait_for

SUCCESS = {
    "value",
    "value-delayed",
    "fast",
    "immediate",
    "delayed",
    "duplicate",
    "reordered",
    "navigate",
    "unrelated",
}
REFUSE = {"getter-move", "before", "menu", "getter-before"}


def correct(row: Row) -> bool:
    mode = row["mode"]
    count = int(mode not in REFUSE)
    if (
        row["callbacks"] != count
        or row["hits"] != count - int(mode.endswith("absent"))
        or row["wrong"]
    ):
        return False
    if (mode.startswith("getter-") or mode == "protected") and not row["diverted"]:
        return False
    if mode in SUCCESS:
        return bool(row["verified"] and row["recognition_ns"] >= row["effect_ns"] > row["start_ns"])
    if mode in {"late", "cancel"} and row["effect_ns"] <= row["returned_ns"]:
        return False
    if mode in REFUSE:
        expected = "ActionUnsupportedForEnvironment" if mode == "menu" else "SnapshotStale"
    else:
        expected = "cancelled" if mode == "cancel" else "SKY_CUA_ACTION_OUTCOME_UNKNOWN"
    return not row["verified"] and not row["ack"] and row["code"] == expected


def observe(live: Driver, pid: int, via: str) -> Row:
    if via != "mcp":
        return live.observe(True, Trace(1))
    live.calls += 1
    reply = live.desktop.client.tools_call(
        live.calls,
        "observe",
        {"surface": "desktop", "pid": pid, "window_id": str(live.owner), "element_limit": 1500},
    )
    assert not reply.get("isError"), reply
    return grouped_structured_result(reply)


def attempt(live: Driver, pid: int, row: Row) -> None:
    via, mode = row["via"], row["mode"]
    baseline = (
        "value" if mode == "getter-move" else "immediate" if mode.startswith("getter-") else mode
    )
    if mode == "navigate":
        # Reveal becomes Cedar in the same callback that changes the title.
        command("navigate")
        command("arm-immediate")
    else:
        command("check-" + baseline)
    shot = observe(live, pid, via)
    label = "Reveal" if mode == "navigate" else WORDS[0]
    index = control(shot, "button", label)["element_index"]
    args: Row = {"element_index": index}
    if via != "poll":
        args["effect"] = {
            "kind": "window_title",
            "expected": "Keypad" if mode == "before" else "Keypad 1",
        }
    if mode.startswith("value") or mode in {"protected", "getter-move"}:
        args["effect"] = {
            "kind": "value",
            "expected": "Complete",
            "element_index": control(shot, "text", "Ready")["element_index"],
        }
    if mode.startswith("getter-"):
        command("arm-" + mode)
    result: Row
    row["start_ns"] = now()
    if via == "mcp":
        live.calls += 1
        reply = live.desktop.client.tools_call(
            live.calls,
            "desktop_action",
            dict(
                args,
                **appshot_action_fences(shot),
                operation="press",
                pid=pid,
                window_id=str(live.owner),
            ),
        )
        payload = grouped_structured_result(reply)
        result = {**payload.get("outcome", payload), "effect": payload.get("effect")}
    else:
        assert live.cell
        method = "press"
        if mode == "menu":
            method = "perform_action"
            args["action"] = "show_menu"

        def cancel(_: str) -> None:
            wait_for(lambda: bool(ledger()["callbacks"]), "AX callback")

        result = live.cell(
            "Press observed button",
            f"show(await sky.{method}({{observation:shot.observation,...{json.dumps(args)}}}).catch(e=>({{success:false,code:e.code}})))",
            cancel_when=cancel if mode == "cancel" else None,
        ) or {"code": "cancelled"}
    row["returned_ns"] = now()
    receipt: Row = result.get("effect") or {}
    row.update(
        code=result.get("code"),
        ack=bool(result.get("success")),
        verified=receipt.get("outcome") == "verified",
        reads=receipt.get("reads"),
        fallback=receipt.get("fallback_reads"),
        polls=0,
    )
    if via == "poll" and row["ack"]:
        while row["polls"] < 4 and not row["verified"]:
            assert live.cell
            title = live.cell(
                "Read the entire window",
                """shot=await sky.get_app_state({target,request_id:'poll'});
                show(shot.application.window_title ?? shot.appshot.title ?? null)""",
            )
            row["polls"] += 1
            row["verified"] = title == "Keypad 1"
    row["recognition_ns"] = now() if row["verified"] else 0
    if mode in {"late", "cancel"}:
        wait_for(lambda: bool(ledger()["hits"]), "late publication", 4)
    time.sleep(0.06)
    state = ledger()
    hits = state["hits"]
    if mode == "navigate":
        assert len(hits) == 1 and hits[0]["cue"] >= hits[0]["ns"]
    row.update(
        callbacks=len(state["callbacks"]),
        hits=len(hits),
        wrong=sum(not h["owner"] or h["key"] != 0 for h in hits),
        diverted=state["diverted"],
        effect_ns=hits[0]["ns"] if hits else 0,
        callback_ns=state["callbacks"][0] if state["callbacks"] else 0,
    )
    row["ok"] = correct(row)


def run_checked(repetitions: int) -> None:
    install()
    restart_service()
    manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
    assert (
        hashlib.sha256(SERVICE.read_bytes()).hexdigest()
        == manifest["sha256"][str(SERVICE.relative_to(INSTALL))]
    )
    rows: list[Row] = []
    try:
        with fixture("Effects", binary="Effects") as pid:
            bring_forward("Effects", pid)
            with driver("visible", pid, True) as live:
                command("reset")
                # Semantic AX actions do not move either pointer. Use one
                # untimed desktop action to establish the normal visible overlay.
                shot = live.desktop.observe(live.owner)
                setup = live.desktop.call(
                    "desktop_pointer",
                    operation="click",
                    **appshot_action_fences(shot),
                    element_index=control(shot, "button", WORDS[0])["element_index"],
                )
                assert setup["agent_cursor"]["visible"]
                wait_for(lambda: len(ledger()["hits"]) == 1, "cursor setup")
                sock = live.endpoint.with_name("agent-cursor.sock")
                host = service_pid(sock)
                routes = ["js", "mcp", "poll"]
                trials = [
                    (via, mode, n)
                    for n in range(repetitions + 1)
                    for mode in ("fast", "immediate", "delayed")
                    for via in (routes if n % 2 == 0 else routes[::-1])
                ]
                trials.extend(
                    [
                        ("js", mode, -1)
                        for mode in (
                            "duplicate",
                            "reordered",
                            "navigate",
                            "unrelated",
                            "ambiguous",
                            "getter-move",
                            "value",
                            "value-delayed",
                            "value-absent",
                            "protected",
                            "before",
                            "menu",
                            "getter-before",
                            "getter-after",
                            "redirect",
                            "absent",
                        )
                    ]
                )
                trials.extend([("mcp", "navigate", -1), ("mcp", "late", -1), ("js", "cancel", -1)])
                for via, mode, n in trials:
                    show(sock, live.owner)
                    before = sample()
                    row: Row = {"via": via, "mode": mode, "block": n, "ok": False}
                    rows.append(row)
                    attempt(live, pid, row)
                    view = sample()
                    row["pointer"] = view["pointer"]
                    row["panels"] = [
                        [
                            w["bounds"]
                            for w in snap["windows"]
                            if w["owner"] == HOST and w["pid"] == host and w["alpha"] > 0
                        ]
                        for snap in (before, view)
                    ]
                    row["ok"] &= before["pointer"] == view["pointer"] and all(row["panels"])
                    print(json.dumps(row), flush=True)
    finally:
        markers = lines(CONTROL / "visible.jsonl")
        for r in rows:
            end = r.get("recognition_ns") or r.get("returned_ns", 0)
            observed = [m for m in markers if r.get("start_ns", 0) <= m["ns"] <= end]
            r["ax_trips"] = sum(m["event"] == "ax_trip" for m in observed)
            for name in ("ax_action_return", "ax_effect_read"):
                times = [m["ns"] for m in observed if m["event"] == name]
                r[name + "_ns"] = times[0] if len(times) == 1 else None
            if r["mode"] in SUCCESS:
                r["ok"] &= bool(
                    r["ax_action_return_ns"] and (r["via"] == "poll" or r["ax_effect_read_ns"])
                )
        (EVIDENCE / "checked.json").write_text(json.dumps(rows, indent=2))
    assert all(r["ok"] for r in rows)
