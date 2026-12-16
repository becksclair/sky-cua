"""Installed MCP client: several presses in one call, and waiting for a change.

The AppKit fixtures log every callback. That log, never the reply, decides what
was pressed. No model takes part, so the times exclude model turns.
"""

from __future__ import annotations

import hashlib
import json
import statistics
import time
from collections.abc import Callable
from typing import Any

from effect_trace import now
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import INSTALL, SERVICE, install, restart_service
from macos_qa.delivery import Payload, control
from macos_qa.effects import WORDS, Driver, command, driver, ledger
from macos_qa.probes import EVIDENCE, bring_forward, fixture, sample, wait_for
from macos_qa.sequence import CASES, check_hits, expected

MS = 1_000_000


def title(expected_title: str) -> Payload:
    return {"kind": "window_title", "expected": expected_title}


class Client:
    def __init__(self, live: Driver, pid: int):
        self.live = live
        self.window = {"pid": pid, "window_id": str(live.owner)}
        self.rows: list[Payload] = []

    def tool(self, name: str, **args: Any) -> tuple[bool, Payload, float]:
        self.live.calls += 1
        start = now()
        reply = self.live.desktop.client.tools_call(self.live.calls, name, args)
        elapsed = (now() - start) / MS
        result = grouped_structured_result(reply)
        self.rows.append(
            {"tool": name, "args": args, "error": reply.get("isError"), "ms": elapsed}
            | ({} if name == "observe" else {"result": result})
        )
        return bool(reply.get("isError")), result, elapsed

    def observe(self) -> Payload:
        error, shot, _ = self.tool("observe", surface="desktop", **self.window, element_limit=1500)
        assert not error, shot
        return shot

    def act(self, shot: Payload, operation: str, **args: Any) -> tuple[bool, Payload, float]:
        return self.tool(
            "desktop_action",
            operation=operation,
            # Only a press names its window. Other operations use the observation's.
            **(self.window if operation == "press" else {}),
            **appshot_action_fences(shot),
            **args,
        )


def settle(client: Client, app: str, role: str, pid: int) -> None:
    """First use can raise a system reminder that takes focus. Let it, then refocus."""
    shot = client.observe()
    name = WORDS[0] if app == "Effects" else CASES[app][0]
    error, result, _ = client.act(
        shot, "activate", element_index=control(shot, "button", name)["element_index"]
    )
    assert not error, result
    time.sleep(5)
    bring_forward(role, pid)
    for _ in range(12):
        assert sample()["front"] == pid, "something took focus after the first action"
        time.sleep(0.25)


def statuses(result: Payload) -> list[str]:
    return [step["status"] for step in result["steps"]]


def press_plans(client: Client, app: str, pid: int) -> None:
    role = app.replace(" ", "")
    owner = client.live.owner
    # The fourth keypad button is gone or renamed after the second press. The
    # reading list keeps its order, so the same faults land on other steps.
    faults = (
        [
            ("editable-removed", 3, "control_not_found"),
            ("editable-duplicate", 2, "control_not_found"),
        ]
        if app == "Keypad"
        else [("editable-duplicate", 3, "control_ambiguous")]
    )
    cases = [
        ("normal", "sequence", 4, "all_verified"),
        ("editable", "checked_presses", 4, "all_verified"),
        *((mode, "checked_presses", count, stop) for mode, count, stop in faults),
    ]
    for mode, route, count, stop in cases:
        bring_forward(role, pid, mode)
        pointer = sample()["pointer"]
        shot = client.observe()
        steps = [
            {"element_index": control(shot, "button", name)["element_index"], "effect": title(t)}
            for name, t in zip(CASES[app], expected(app), strict=True)
        ]
        error, result, _ = client.act(shot, "press", steps=steps, reversible=True)
        check_hits(app, owner, ledger()["hits"], count)
        assert result["route"] == route and result["stop_reason"] == stop, result
        assert error == (count < 4) and result["verified_count"] == count, result
        want = ["verified"] * count + ["refused"] * (count < 4) + ["not_started"] * (3 - count)
        assert statuses(result) == want, result
        update = result["observation_update"]
        assert update["available"] and update["status"] == "changed", update
        assert update["title"] == expected(app)[count - 1], update
        if count == 4:
            follow_up(client, app, shot["elements"], update)
        assert sample()["pointer"] == pointer
        print(app, mode, route, stop, flush=True)


def follow_up(client: Client, app: str, before: list[Payload], update: Payload) -> None:
    """The returned IDs drive the next action without another observation.

    A diff lists only what changed, so the other indices are still the old ones.
    """
    name = CASES[app][0]
    controls = update["controls"] if update["mode"] == "current_list" else before
    [index] = [
        c["element_index"] for c in controls if c["role"] == "button" and c.get("name") == name
    ]
    wanted = update["title"] + name if app == "Keypad" else f"{app} - {name}"
    error, result, _ = client.act(update, "press", element_index=index, effect=title(wanted))
    assert not error and result["effect"]["outcome"] == "verified", result
    assert len(ledger()["hits"]) == 5 and ledger()["hits"][-1]["key"] == name


def activate(client: Client, mode: str) -> tuple[Payload, float]:
    command("check-" + mode)
    shot = client.observe()
    error, result, elapsed = client.act(
        shot, "activate", element_index=control(shot, "button", WORDS[0])["element_index"]
    )
    assert not error and len(ledger()["callbacks"]) == 1, result
    return result["observation_update"], elapsed


def waiting(client: Client) -> None:
    update, _ = activate(client, "immediate")
    assert update["status"] == "changed" and update["title"] == "Keypad 1", update

    # The title changes 250 ms after the callback.
    update, _ = activate(client, "delayed")
    assert update["status"] == "changed" and update["title"] == "Keypad 1", update
    assert update["captures"] > 1 and update["waited_ms"] >= 100, update

    update, elapsed = activate(client, "absent")
    assert update["status"] == "unchanged" and not ledger()["hits"], update
    assert 1 < update["captures"] <= 4 and elapsed < 3000, (update, elapsed)
    print("waiting", update["captures"], update["waited_ms"], flush=True)


def mixed_effects(client: Client) -> None:
    command("check-value")
    shot = client.observe()
    buttons = [control(shot, "button", word)["element_index"] for word in WORDS]
    cue = control(shot, "text", "Ready")["element_index"]
    effects = [{"kind": "value", "expected": "Complete", "element_index": cue}] + [
        title(f"Keypad {n}") for n in (2, 3, 4)
    ]
    steps = [
        {"element_index": index, "effect": effect}
        for index, effect in zip(buttons, effects, strict=True)
    ]

    # Every refusal here happens before input.
    for extra in ({}, {"reversible": True, "background_only": True}):
        error, result, _ = client.act(shot, "press", steps=steps, **extra)
        assert error and not ledger()["callbacks"], result
    error, result, _ = client.act(
        shot, "press", steps=steps, reversible=True, include_observation=False
    )
    assert not error and result["route"] == "checked_presses", result
    assert [hit["key"] for hit in ledger()["hits"]] == [0, 1, 2, 3]
    assert "observation_update" not in result

    # The first effect lands after its deadline. The second press is never sent.
    command("check-late")
    shot = client.observe()
    second = control(shot, "button", WORDS[1])["element_index"]
    steps = [
        {"element_index": buttons[0], "effect": title("Keypad 1")},
        {
            "element_index": second,
            "effect": {"kind": "selected", "element_index": second, "expected": True},
        },
    ]
    error, result, _ = client.act(shot, "press", steps=steps, reversible=True)
    assert error and statuses(result) == ["unknown", "not_started"], result
    wait_for(lambda: bool(ledger()["hits"]), "late publication", 4)
    assert len(ledger()["callbacks"]) == 1
    print("mixed effects", flush=True)


def time_routes(client: Client, role: str, pid: int, repetitions: int) -> Payload:
    """Four keypad presses by each route. Tool time only, without model turns."""
    names, titles = CASES["Keypad"], expected("Keypad")

    def old(shot: Payload) -> int:
        for i, (name, want) in enumerate(zip(names, titles, strict=True)):
            shot = client.observe() if i else shot
            index = control(shot, "button", name)["element_index"]
            error, result, _ = client.act(
                shot, "press", element_index=index, effect=title(want), include_observation=False
            )
            assert not error, result
        client.observe()
        return 9

    def plan(shot: Payload) -> int:
        steps = [
            {"element_index": control(shot, "button", name)["element_index"], "effect": title(want)}
            for name, want in zip(names, titles, strict=True)
        ]
        error, result, _ = client.act(shot, "press", steps=steps, reversible=True)
        assert not error, result
        return 2

    routes: dict[str, tuple[str, Callable[[Payload], int]]] = {
        "observe_each_press": ("normal", old),
        "steps_sequence": ("normal", plan),
        "steps_checked": ("editable", plan),
    }
    samples: dict[str, list[float]] = {name: [] for name in routes}
    calls: dict[str, int] = {}
    for n in range(repetitions + 1):
        for name, (mode, run) in routes.items():
            bring_forward(role, pid, mode)
            start = now()
            calls[name] = run(client.observe())
            elapsed = (now() - start) / MS
            check_hits("Keypad", client.live.owner, ledger()["hits"], 4)
            if n:
                samples[name].append(elapsed)
    return {
        name: {"calls": calls[name], "median_ms": statistics.median(values), "ms": values}
        for name, values in samples.items()
    }


def run_fast_actions(repetitions: int) -> None:
    install()
    restart_service()
    manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
    assert (
        hashlib.sha256(SERVICE.read_bytes()).hexdigest()
        == manifest["sha256"][str(SERVICE.relative_to(INSTALL))]
    )
    for app in (*CASES, "Effects"):
        role = app.replace(" ", "")
        with fixture(role, binary=role) as pid:
            bring_forward(role, pid)
            window = "Keypad" if app == "Effects" else app
            with driver("visible", pid, False, title=window) as live:
                client = Client(live, pid)
                try:
                    settle(client, app, role, pid)
                    if app == "Effects":
                        waiting(client)
                        mixed_effects(client)
                        continue
                    press_plans(client, app, pid)
                    if app == "Keypad":
                        timing = time_routes(client, role, pid, repetitions)
                        (EVIDENCE / "timing.json").write_text(json.dumps(timing, indent=2))
                        print(json.dumps(timing), flush=True)
                except BaseException:
                    # Says which application held the screen when a check failed.
                    (EVIDENCE / f"{role}-failed.json").write_text(json.dumps(sample(), indent=2))
                    raise
                finally:
                    (EVIDENCE / f"{role}-calls.json").write_text(json.dumps(client.rows, indent=2))
