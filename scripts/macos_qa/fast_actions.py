"""Installed MCP client: acting on the returned observation, and waiting for a change.

The AppKit fixtures log every callback. That log, never the reply, decides what
was pressed. No model takes part, so the times exclude model turns.
"""

from __future__ import annotations

import hashlib
import json
import statistics
import time
from typing import Any

from effect_trace import now
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import INSTALL, SERVICE, install, restart_service
from macos_qa.delivery import Payload, control
from macos_qa.effects import WORDS, Driver, command, driver, ledger
from macos_qa.probes import EVIDENCE, bring_forward, fixture, let_sharing_notice_pass, sample
from macos_qa.sequence import CASES, check_hits, expected

MS = 1_000_000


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
            **self.window | appshot_action_fences(shot) | args,
        )


def settle(client: Client, app: str, role: str, pid: int) -> None:
    shot = client.observe()
    name = WORDS[0] if app == "Effects" else CASES[app][0]
    error, result, _ = client.act(
        shot, "activate", element_index=control(shot, "button", name)["element_index"]
    )
    assert not error, result
    let_sharing_notice_pass()
    bring_forward(role, pid)
    for _ in range(12):
        assert sample()["front"] == pid, "something took focus after the first action"
        time.sleep(0.25)


def press_all(client: Client, app: str, *, look: bool) -> int:
    """Press every button in order. Without `look`, only the replies give the next IDs."""
    shot = client.observe()
    buttons = {name: control(shot, "button", name)["element_index"] for name in CASES[app]}
    calls = 1
    for name, wanted in zip(CASES[app], expected(app), strict=True):
        error, result, _ = client.act(
            shot, "activate", element_index=buttons[name], include_observation=not look
        )
        assert not error, result
        calls += 1
        if look:
            assert "observation_update" not in result
            shot = client.observe()
            buttons = {name: control(shot, "button", name)["element_index"] for name in CASES[app]}
            calls += 1
            continue
        shot = result["observation_update"]
        assert shot["available"] and shot["status"] == "changed", shot
        assert shot["title"] == wanted, shot
        # A diff lists only what changed, so the other indices are still the old ones.
        if shot["mode"] == "current_list":
            buttons = {c["name"]: c["element_index"] for c in shot["controls"] if c.get("name")}
    return calls


def press_control_steps(client: Client, app: str) -> int:
    """Press four known visible buttons in one control-only press(steps=...) call."""
    shot = client.observe()
    steps = [
        {"element_index": control(shot, "button", name)["element_index"]} for name in CASES[app]
    ]
    error, result, _ = client.act(shot, "press", steps=steps, reversible=True)
    assert not error, result
    assert result["route"] == "control_presses", result
    assert result["all_completed"] and not result["all_verified"], result
    assert result["changed_count"] == 4 and result["verified_count"] == 0, result
    assert [step["status"] for step in result["steps"]] == ["changed"] * 4, result
    update = result["observation_update"]
    assert update["available"] and update["status"] == "changed", update
    assert update["title"] == expected(app)[-1], update
    return 2


def control_only_steps(client: Client, app: str, pid: int) -> None:
    role = app.replace(" ", "")
    bring_forward(role, pid)
    pointer = sample()["pointer"]
    shot = client.observe()
    steps = [
        {"element_index": control(shot, "button", name)["element_index"]} for name in CASES[app]
    ]
    for extra in ({}, {"reversible": False}, {"reversible": True, "background_only": True}):
        error, result, _ = client.act(shot, "press", steps=steps, **extra)
        assert error and not ledger()["hits"], result

    press_control_steps(client, app)
    check_hits(app, client.live.owner, ledger()["hits"], 4)
    assert sample()["pointer"] == pointer

    faults = (
        [("removed", 2, "control_not_found")]
        if app == "Keypad"
        else [("duplicate", 3, "control_ambiguous")]
    )
    for mode, count, stop in faults:
        bring_forward(role, pid, mode)
        shot = client.observe()
        steps = [
            {"element_index": control(shot, "button", name)["element_index"]} for name in CASES[app]
        ]
        error, result, _ = client.act(shot, "press", steps=steps, reversible=True)
        assert error, result
        assert result["route"] == "control_presses", result
        assert result["stop_reason"] == stop, result
        assert result["changed_count"] == count and result["verified_count"] == 0, result
        assert [step["status"] for step in result["steps"]] == (
            ["changed"] * count + ["refused"] + ["not_started"] * (4 - count - 1)
        ), result
        check_hits(app, client.live.owner, ledger()["hits"], count)
    print(app, "control-only steps", flush=True)


def control_only_no_change(client: Client) -> None:
    """A control-only step that changes nothing stops immediately and never repeats."""
    command("check-absent")
    shot = client.observe()
    steps = [
        {"element_index": control(shot, "button", WORDS[0])["element_index"]},
        {"element_index": control(shot, "button", WORDS[1])["element_index"]},
    ]
    error, result, _ = client.act(shot, "press", steps=steps, reversible=True)
    assert error, result
    assert result["route"] == "control_presses", result
    assert result["stop_reason"] == "no_visible_change", result
    assert result["changed_count"] == 0 and result["verified_count"] == 0, result
    assert [step["status"] for step in result["steps"]] == ["unchanged", "not_started"], result
    assert len(ledger()["callbacks"]) == 1, ledger()
    print("control-only no change", flush=True)


def returned_observation(client: Client, app: str, pid: int) -> None:
    role = app.replace(" ", "")
    bring_forward(role, pid)
    pointer = sample()["pointer"]
    shot = client.observe()
    index = control(shot, "button", CASES[app][0])["element_index"]
    for wrong in ({"pid": pid + 1}, {"window_id": str(client.live.owner + 1)}):
        error, result, _ = client.act(shot, "activate", element_index=index, **wrong)
        assert error and result["code"] == "ObservationWindowMismatch", result
        assert not ledger()["hits"]

    press_all(client, app, look=False)
    check_hits(app, client.live.owner, ledger()["hits"], 4)
    assert sample()["pointer"] == pointer
    print(app, "returned observation", flush=True)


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


def drawn_cursor(client: Client) -> None:
    """Clicks that change nothing, with Sky's cursor drawn into every image."""
    command("check-absent")
    shot = client.observe()
    for count, word in enumerate(WORDS[:2], 1):
        _, pixel = client.live.desktop.point(shot, control(shot, "button", word))
        error, result, _ = client.tool(
            "desktop_pointer", operation="click", **pixel, **appshot_action_fences(shot)
        )
        assert not error and len(ledger()["callbacks"]) == count, result
        update = result["observation_update"]
        assert update["status"] == "unchanged" and not update["pixels_changed"], update
        assert "image_reasons" not in update, update
        shot = client.observe()
        assert "undrawn_frame_sha256" in shot["observation"], "the cursor was not drawn"
    print("drawn cursor", flush=True)


def time_routes(client: Client, pid: int, repetitions: int) -> Payload:
    """Four keypad presses across routes. Excludes model turns."""
    routes = {
        "observe_each_press": lambda: press_all(client, "Keypad", look=True),
        "returned_observation": lambda: press_all(client, "Keypad", look=False),
        "control_steps": lambda: press_control_steps(client, "Keypad"),
    }
    samples: dict[str, list[float]] = {name: [] for name in routes}
    calls: dict[str, int] = {}
    for n in range(repetitions + 1):
        for name, run in routes.items():
            bring_forward("Keypad", pid)
            start = now()
            calls[name] = run()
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
    cases = [*((app, "visible") for app in (*CASES, "Effects")), ("Effects", "drawn")]
    for app, mode in cases:
        role = app.replace(" ", "")
        with fixture(role, binary=role) as pid:
            bring_forward(role, pid)
            window = "Keypad" if app == "Effects" else app
            with driver(mode, pid, False, title=window) as live:
                client = Client(live, pid)
                try:
                    settle(client, app, role, pid)
                    if app == "Effects":
                        if mode == "drawn":
                            drawn_cursor(client)
                        else:
                            waiting(client)
                            control_only_no_change(client)
                        continue
                    returned_observation(client, app, pid)
                    control_only_steps(client, app, pid)
                    if app == "Keypad":
                        timing = time_routes(client, pid, repetitions)
                        (EVIDENCE / "timing.json").write_text(json.dumps(timing, indent=2))
                        print(json.dumps(timing), flush=True)
                except BaseException:
                    # Says which application held the screen when a check failed.
                    (EVIDENCE / f"{role}-{mode}-failed.json").write_text(
                        json.dumps(sample(), indent=2)
                    )
                    raise
                finally:
                    (EVIDENCE / f"{role}-{mode}-calls.json").write_text(
                        json.dumps(client.rows, indent=2)
                    )
