"""Covered AppKit controls and menus: window order, focus and exact effects.

The same control is used by the app itself, by an element press and by a
coordinate click. The fixture logs each callback and a separate process
samples the window order, so neither comes from the code under test.
"""

from __future__ import annotations

import time
from contextlib import ExitStack
from pathlib import Path

from live_desktop_smoke import appshot_action_fences
from macos_qa.appshot import rpc
from macos_qa.delivery import Desktop, Payload, ToolFailure, control, daemon, save
from macos_qa.overlay import command, labelled, lines
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, process, sample, wait_for

FIXTURE = str(BUILD / "OverlayFixture")
WATCH = EVIDENCE / "menu-window-order.jsonl"
RAISED = "WindowOrderChanged"
UNKNOWN = "CuaActionOutcomeUnknown"


def timeline(started: float, names: dict[int, str], pid: int, cover: int) -> list[Payload]:
    """Each change of the fixture windows' order, focus or the pointer."""
    out: list[Payload] = []
    for tick in lines(WATCH):
        if tick["time"] < started:
            continue
        order = [
            names.get(w["id"], "menu")
            for w in tick["order"]
            if w["pid"] in (pid, cover) and w["bounds"]["Width"] > 50
        ]
        state = {"order": order, "front": tick["front"], "pointer": tick["pointer"]}
        if not out or {k: out[-1][k] for k in state} != state:
            out.append({"ms": round((tick["time"] - started) * 1000), **state})
    return out


def cursor_under_menu(opened: Payload, target: int, pid: int, point: Payload) -> None:
    menu = next(w for w in opened["windows"] if w["pid"] == pid and w["layer"] == 101)
    bounds = menu["bounds"]
    for axis, extent in (("X", "Width"), ("Y", "Height")):
        assert bounds[axis] <= point[axis.lower()] < bounds[axis] + bounds[extent]
    names = {target: "Target", menu["id"]: "menu"}
    assert labelled(opened["windows"], names) == ("menu", "panel", "Target")


def follow_up(desktop: Desktop, shot: Payload, then: str) -> list[str]:
    """Follow the press with another call before the menu opens or after it closes."""
    fences = appshot_action_fences(shot)
    if then == "cua-activate":
        time.sleep(3)
        reply = rpc(
            Path(desktop.env["SKY_CUA_SERVICE_SOCKET_PATH"]),
            "mac_action",
            context={
                "session_id": "menu",
                "turn_id": "activate",
                "appshot_id": fences["appshot_id"],
            },
            window=shot["window"],
            snapshot_id=fences["snapshot_id"],
            operation={"kind": "activate_window"},
        )
        assert reply["type"] == "mac_action" and reply["outcome"]["success"], reply
        return [d["code"] for d in reply["outcome"]["diagnostics"]]
    if then == "late-activate":
        time.sleep(3)  # The menu has raised the window and closed again.
    if then.endswith("activate"):
        result = desktop.call("activate_window", window_id=str(shot["window_id"]))
        shown = (result["outcome"], result["destination_appshot"])
        return [d["code"] for part in shown for d in part["diagnostics"]]
    count = control(shot, "button", "Count")["element_index"]
    if then == "press":
        try:
            result = desktop.call(
                "desktop_pointer", operation="click", **fences, element_index=count
            )
        except ToolFailure as error:
            # An opening menu can hold up the app's answer to this press.
            if error.result.get("code") != UNKNOWN:
                raise
            result = error.result
            return [UNKNOWN, *(d["code"] for d in result.get("diagnostics", []))]
    else:
        refusal = "ActionRequiresPhysicalInput"
        result = desktop.call(
            "desktop_semantic",
            operation="expand",
            **fences,
            element_index=count,
            expected_error=refusal,
        )
    return [d["code"] for d in result["diagnostics"]]


def case(desktop: Desktop, route: str, title: str, what: str, then: str = "") -> None:
    label = f"menu-{route}-{title.lower()}-{what}" + (f"-{then}" if then else "")
    log = EVIDENCE / f"{label}.log"
    with ExitStack() as stack:
        pid = stack.enter_context(process(label, [FIXTURE, "Menu", str(CONTROL)]))
        wait_for(lambda: sum("created" in e for e in lines(log)) == 3, "menu windows")
        windows = {e["created"]: e["window"] for e in lines(log) if "created" in e}
        cover = stack.enter_context(process(label + "-cover", [FIXTURE, "Cover", str(CONTROL)]))
        wait_for(lambda: any(w["pid"] == cover for w in sample()["windows"]), "cover")
        command("Menu", f"{title} behind")
        if then in ("edge", "overlap"):
            command("Menu", f"{title} {then}")
        command("Cover", "cover")
        wait_for(lambda: sample()["front"] == cover, "cover activation")
        time.sleep(0.5)

        target = windows[title]
        if then == "cua-activate":
            # Use one session-owned snapshot for the MCP press and CUA activation.
            window = {"window_id": str(target), "pid": pid}
            reply = rpc(
                Path(desktop.env["SKY_CUA_SERVICE_SOCKET_PATH"]),
                "mac_appshot",
                context={"session_id": "menu", "turn_id": "capture"},
                request_id="menu",
                target=window,
            )
            assert "result" in reply, reply
            raw = reply["result"]["appshot"]
            assert raw["window_id"] == window["window_id"]
            assert raw["action_snapshot"]["session_id"] == "menu"
            shot: Payload = {
                **raw,
                "window": window,
                "elements": raw["semantic_projection"]["elements"],
                "snapshot_id": raw["action_snapshot"]["snapshot_id"],
            }
        else:
            shot = desktop.observe(target)
        if what in ("count", "menu"):
            element = control(shot, "button", "Count" if what == "count" else "Show menu")
        else:
            # Place the others by the button, 120 points wide and 40 high.
            element = control(shot, "button", "Count")
            rect = element["bounds"]
            x, y = {"popup": (320, 0), "hit": (0, -120), "text": (180, -125)}[what]
            scale = rect["width"] / 120
            element["bounds"] = {**rect, "x": rect["x"] + x * scale, "y": rect["y"] + y * scale}
            if route == "press":
                (element,) = (e for e in shot["elements"] if "AXPopUpButton" in str(e))
        point, pixels = desktop.point(shot, element)

        before = sample(*point)
        if then == "overlap":
            ids = [w["id"] for w in before["windows"]]
            assert ids.index(windows["Sibling"]) < ids.index(target)
            bounds = before["windows"][ids.index(windows["Sibling"])]["bounds"]
            assert bounds["X"] <= point[0] < bounds["X"] + bounds["Width"]
            assert bounds["Y"] <= point[1] < bounds["Y"] + bounds["Height"]
        assert before["front"] == before["hit"] == cover, before
        started = time.time()
        codes: list[str] = []
        result: Payload = {}
        if route == "self":
            command("Menu", f"{title} {what}")
        else:
            where: Payload = (
                pixels if route == "click" else {"element_index": element["element_index"]}
            )
            # An observation in the reply would receive the raise and outwait these timings.
            result = desktop.call(
                "desktop_pointer",
                operation="click",
                include_observation=then == "look",
                **appshot_action_fences(shot),
                **where,
            )
            codes = [d["code"] for d in result["diagnostics"]]
        returned_ms = round((time.time() - started) * 1000)
        one_call = then in ("", "edge", "overlap", "look")
        second = [] if one_call else follow_up(desktop, shot, then)
        second_ms = round((time.time() - started) * 1000)
        time.sleep(1.4)
        during = sample(*point)
        time.sleep(3)
        after = sample(*point)
        later = [d["code"] for _ in range(2) for d in desktop.observe(target)["diagnostics"]]

        names = {v: k for k, v in windows.items()} | {
            w["id"]: "Cover" for w in before["windows"] if w["pid"] == cover
        }
        trace = timeline(started, names, pid, cover)
        events = [
            {**e, "ms": round((e["time"] - started) * 1000)}
            for e in lines(log)
            if e.get("time", 0) >= started
        ]
        report = {
            "case": label,
            "returned_ms": returned_ms,
            "codes": codes,
            "then": [second_ms, second],
            "later": later,
            "message": result.get("message"),
            "hits": [s.get("hit") for s in (before, during, after)],
            "pids": {"target": pid, "cover": cover},
            "point": point,
            "trace": trace,
            "events": events,
        }
        save(label, report)
        raised = next(
            (t["ms"] for t in trace if t["order"].index(title) < t["order"].index("Cover")), None
        )
        effects = [e["effect"] for e in events if "effect" in e]
        tracking = [e["ms"] for e in events if "tracking" in e]
        print(
            f"{label}: returned {returned_ms} ms, raised {raised} ms, effects {effects}, "
            f"menu {tracking}, codes {codes}, then {second_ms} ms {second}, later {later}",
            flush=True,
        )

        opens_menu = what in ("menu", "popup")
        foreground = route == "click" and what == "popup"
        expected = [] if what == "popup" else [what]
        assert effects == expected + ["count"] * (then == "press"), effects
        assert len(tracking) == (2 if opens_menu else 0), tracking
        if opens_menu:
            # The fixture closes the menu after 1.5 s. Activating the app does too.
            assert then == "activate" or tracking[1] - tracking[0] > 1300, tracking
            assert any("menu" in t["order"] for t in trace[:-1]), trace
            assert "menu" not in trace[-1]["order"], trace
        assert (raised is not None) == (opens_menu or route == "click"), trace
        assert after["hit"] == (cover if raised is None else pid), after
        if foreground:
            assert "ProcessTargetedInputUnavailable" in codes, codes
            assert trace[-1]["front"] == pid and RAISED not in codes + later
            return
        if then in ("late-activate", "cua-activate"):
            assert raised and returned_ms < raised < second_ms, report
            assert second.count(RAISED) == 1 and RAISED not in codes + later, report
            return
        if then == "activate":
            # The caller asked for this raise.
            assert raised and raised < second_ms and RAISED not in codes + second + later, report
            return
        if then == "look":
            # The reply's own observation received the notice, so the reply must carry it.
            assert raised and codes.count(RAISED) == 1 and RAISED not in later, report
            return
        if then and then != "edge":
            # The raise can land during the second call, which then reports it.
            assert raised and raised > returned_ms, (raised, returned_ms)
        for tick in trace:
            assert tick["front"] == cover and tick["pointer"] == before["pointer"], tick
        if route == "self":
            return
        # A raise is reported once, by whichever response first could know.
        assert [*codes, *second, *later].count(RAISED) == (raised is not None), (codes, later)
        assert (RAISED in codes) or raised is None or raised > returned_ms - 60, (codes, raised)
        assert ("Watching window order" in result["message"]) == (RAISED not in codes), result
        if route == "press" and what == "menu" and not then:
            cursor_under_menu(during, target, pid, result["agent_cursor"]["native_point"])


def menu_commands(desktop: Desktop) -> None:
    """List the menu bar behind an observed window and press what was listed."""
    socket = Path(desktop.env["SKY_CUA_SERVICE_SOCKET_PATH"])
    label = "menu-commands"
    log = EVIDENCE / f"{label}.log"
    report: list[Payload] = []
    with ExitStack() as stack:
        pid = stack.enter_context(process(label, [FIXTURE, "Menu", str(CONTROL)]))
        wait_for(lambda: sum("created" in e for e in lines(log)) == 3, "menu windows")
        target = next(e["window"] for e in lines(log) if e.get("created") == "Target")
        cover = stack.enter_context(process(label + "-cover", [FIXTURE, "Cover", str(CONTROL)]))
        wait_for(lambda: any(w["pid"] == cover for w in sample()["windows"]), "cover")
        window = {"window_id": str(target), "pid": pid}

        def request(kind: str, turn: str, shot: Payload | None = None, **fields: object) -> Payload:
            context = {"session_id": "menu", "turn_id": turn}
            if shot:
                context["appshot_id"] = shot["appshot_id"]
                fields |= {"window": window, "snapshot_id": shot["action_snapshot"]["snapshot_id"]}
            return rpc(socket, kind, context=context, **fields)

        def look(turn: str) -> Payload:
            reply = request("mac_appshot", turn, request_id=turn, target=window)
            return reply["result"]["appshot"]

        def listed(shot: Payload, turn: str) -> Payload:
            reply = request("mac_menu", turn, shot)
            assert reply["type"] == "mac_menu", reply
            return reply["menu"]

        def press(turn: str, menu: Payload, name: str, **fields: object) -> Payload:
            """Press by the position in `menu` on a new observation, and log the effects."""
            command = next(i for i, c in enumerate(menu["commands"]) if c["path"][-1] == name)
            shot = look(turn + "-look")
            count = len(lines(log))
            started = time.time()
            reply = request(
                "mac_action",
                turn,
                shot,
                operation={
                    "kind": "press_menu",
                    "menu_id": menu["menu_id"],
                    "command": command,
                },
                **fields,
            )
            returned_ms = round((time.time() - started) * 1000)
            time.sleep(0.5)
            effects = [e for e in lines(log)[count:] if "effect" in e]
            report.append(
                {"turn": turn, "returned_ms": returned_ms, "reply": reply, "effects": effects}
            )
            save(label, report)
            print(f"{label}-{turn}: returned {returned_ms} ms, effects {effects}", flush=True)
            return {**reply, "effects": [(e["effect"], e["window"]) for e in effects]}

        command("Cover", "cover")
        wait_for(lambda: sample()["front"] == cover, "cover activation")
        menu = listed(look("covered"), "list-covered")
        shown = {
            " > ".join(c["path"]): {k: v for k, v in c.items() if k != "path"}
            for c in menu["commands"]
        }
        report.append({"covered": menu})
        assert sample()["front"] == cover, "Listing a menu moved the focus"
        assert not menu["focused"] and menu["complete"], menu
        assert shown == {
            "OverlayFixture > About": {"enabled": True},
            "Tools > Make Narrow": {"enabled": True},
            "Tools > Grid": {"enabled": True, "mark": "✓", "shortcut": "Cmd+G"},
            "Tools > Ask…": {"enabled": True},
            "Tools > Locked": {"enabled": False},
            "Tools > Sizes > Small": {"enabled": True},
        }, shown

        strict = press("background", menu, "Small", background_only=True)
        assert strict["code"] == "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE", strict
        assert not strict["effects"] and sample()["front"] == cover, strict
        locked = press("locked", menu, "Locked")
        assert locked["code"] == "ActionUnsupportedForEnvironment", locked
        assert not locked["effects"], locked

        command("Cover", "cover")
        wait_for(lambda: sample()["front"] == cover, "cover activation")
        small = press("small", menu, "Small")
        assert small["outcome"]["success"] and sample()["front"] == pid, small
        assert small["effects"] == [("Small", target)], small

        # The item changes its title, so the same position now means the opposite.
        toggle = press("toggle", menu, "Make Narrow")
        assert toggle["effects"] == [("Make Narrow", target)], toggle
        again = press("toggle-again", menu, "Make Narrow")
        assert again["code"] == "SnapshotStale" and not again["effects"], again
        assert again["message"] == "macOS menu changed; list its commands again", again
        fresh = listed(look("fresh"), "list-fresh")
        assert fresh["focused"], fresh
        wide = press("toggle-back", fresh, "Make Wide")
        assert wide["effects"] == [("Make Wide", target)], wide

        # Pressing a marked item turns it off, so the same press again would turn it on.
        grid = press("mark", fresh, "Grid")
        assert grid["effects"] == [("Grid", target)], grid
        marked = press("mark-again", fresh, "Grid")
        assert marked["code"] == "SnapshotStale" and not marked["effects"], marked
        fresh = listed(look("unmarked"), "list-unmarked")

        # Paste could reach a password prompt that Accessibility does not mark as one.
        command("Menu", "Target secure")
        secure = press("secure-input", fresh, "Small")
        command("Menu", "Target insecure")
        assert secure["code"] == "ActionUnsupportedForEnvironment", secure
        assert not secure["effects"], secure

        # A click on an open context menu lands in the window it was opened from.
        def click(turn: str, name: str, button: str, shot: Payload) -> Payload:
            elements = shot["semantic_projection"]["elements"]
            rect = next(e for e in elements if e["name"] == name)["bounds"]
            at = {"x": rect["x"] + rect["width"] / 2, "y": rect["y"] + rect["height"] / 2}
            # The menu opens below the pointer, so this lies in its first item.
            if turn == "context-unseen":
                at = {"x": at["x"] + 20, "y": at["y"] + 16}
            return request(
                "mac_action",
                turn + "-click",
                shot,
                operation={"kind": "click", **at, "mouse_button": button, "click_count": 1},
            )

        shot = look("context")
        opened = click("context-open", "Count", "right", shot)
        assert opened["outcome"]["success"], opened
        time.sleep(0.5)
        count = len(lines(log))
        unseen = click("context-unseen", "Count", "left", shot)
        assert unseen["code"] == "ActionRequiresPhysicalInput", unseen
        picked = click("context-pick", "Tag", "left", look("context-shown"))
        time.sleep(0.5)
        effects = [(e["effect"], e["window"]) for e in lines(log)[count:] if "effect" in e]
        report.append({"context": [opened, unseen, picked], "effects": effects})
        save(label, report)
        assert picked.get("outcome", {}).get("success"), picked
        assert effects == [("Tag", target)], effects

        # The action has not returned, so only its effect is certain.
        modal = press("modal", fresh, "Ask…")
        assert modal["effects"] == [("Ask…", target)], modal


def run_menu() -> None:
    with process("menu-watch", [FIXTURE, "watch", str(WATCH)]), daemon() as desktop:
        menu_commands(desktop)
        for title, route, controls in (
            ("Target", "self", ("count", "menu", "popup")),
            ("Target", "press", ("count", "menu", "popup")),
            ("Target", "click", ("count", "menu", "popup", "hit", "text")),
            # Its hidden hit counter lies under the window's activation point.
            ("Custom", "click", ("count",)),
        ):
            for what in controls:
                case(desktop, route, title, what)
        # Here the click that makes the window key lies off the display.
        case(desktop, "click", "Target", "count", "edge")
        case(desktop, "click", "Target", "popup", "overlap")
        case(desktop, "press", "Target", "menu", "look")
        case(desktop, "press", "Target", "menu", "cua-activate")
        for then in ("refused", "press", "activate", "late-activate"):
            case(desktop, "press", "Target", "menu", then)
