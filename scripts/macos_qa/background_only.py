"""One installed action per observation, with independent AppKit callbacks and order traces."""

from __future__ import annotations

import json
import time
from contextlib import closing
from dataclasses import dataclass

from live_desktop_smoke import appshot_action_fences
from macos_qa import cancellation, presence
from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    RUNTIME,
    SERVICE,
    environment,
    install,
    installed_client,
    restart_service,
    service_pid,
)
from macos_qa.cua import start_service
from macos_qa.delivery import (
    Desktop,
    Payload,
    control,
    coordinates,
    fixture_order,
    save,
    window_state,
)
from macos_qa.gestures import verify_sampling
from macos_qa.overlay import lines
from macos_qa.packaging import Cell, installed_repl
from macos_qa.probes import (
    CONTROL,
    EVIDENCE,
    Results,
    bring_forward,
    fixture,
    let_sharing_notice_pass,
    process,
    sample,
    wait_for,
)
from macos_qa.strict_editor import editor_keys
from macos_qa.strict_sessions import REFUSAL


def values(command_name: str = "read") -> list[float]:
    state = []
    for role in ("Background", "Shield"):
        command = CONTROL / role
        temporary = CONTROL / "read.tmp"
        temporary.write_text(command_name)
        temporary.replace(command)
        wait_for(lambda command=command: not command.exists(), "read " + role)
        state.extend(json.loads((CONTROL / f"{role}.json").read_text()))
    return state


@dataclass
class Scene:
    desktop: Desktop
    cell: Cell
    target: int
    sibling: int
    cover: int
    pid: int
    shield: int

    def covered(self) -> None:
        bring_forward("Background", self.pid, "peer")
        bring_forward("Shield", self.shield)
        time.sleep(1.0)

    def exercise(
        self, caller: str, action: str, *, level: int | None = None, strict: bool = True
    ) -> None:
        label = f"{caller}-{action}-{'strict' if strict else 'ordinary'}"
        js = caller == "js"
        scroll = action.startswith("rows-")
        foreground = action == "rows-foreground"
        # MCP names the pane by index. The JS control uses a point instead.
        direct = action == "rows-control" and not js
        pane = "Neighbor" if action == "rows-overlay" else "Rows"
        if foreground:
            bring_forward("Background", self.pid)
            time.sleep(0.5)

        def selected(tree: Payload) -> Payload:
            if action == "scroll" and not js:
                return control(tree, "slider", "Level")
            return control(tree, "pane", pane) if scroll else control(tree, "button", "Raise later")

        if js:
            shot = self.cell(
                label,
                """shot=await sky.get_app_state({target,request_id:'check'});
                show({appshot:{bounds:shot.appshot.bounds,
                      semantic_projection:{elements:shot.appshot.semantic_projection.elements}},
                      image:shot.image})""",
            )
            envelope = shot["appshot"]
            elements = envelope["semantic_projection"]
            button = selected(elements)
            size = shot["image"]["dimensions"]
            geometry = (envelope["bounds"], button["bounds"], size["width"], size["height"])
            point, pixels = coordinates(*geometry)
            # A reused guest can still have the pointer at the prior hover.
            if action == "hover" and sample()["pointer"] == list(point):
                width = button["bounds"]["width"]
                point, pixels = coordinates(*geometry, offset=(round(width / 4) / width, 0.5))
            fences = {}
        else:
            shot = self.desktop.observe(self.target)
            elements = shot
            button = selected(shot)
            point, pixels = self.desktop.point(shot, button)
            fences = appshot_action_fences(shot)
        slider = control(elements, "slider", "Level")["element_index"]
        index = button["element_index"]
        if action == "stale":
            self.desktop.observe(self.sibling)
        expected = (
            "SnapshotStale" if action == "stale" else REFUSAL if strict and level is None else None
        )
        if action == "normalized":
            expected = "SKY_CUA_ACTION_OUTCOME_UNKNOWN" if js else "CuaActionOutcomeUnknown"
        direction = "down"
        if scroll:
            expected = None
            if action == "rows-shift":
                command = CONTROL / "Background"
                pending = command.with_suffix(".tmp")
                pending.write_text("shift")
                pending.replace(command)
                wait_for(lambda: not command.exists(), "move observed pane")
                expected = "SnapshotStale"
            direction = "up" if action in ("rows-top", "rows-up") else "down"
        policy = {"background_only": True} if strict else {}
        operation = "slider" if action == "normalized" else action
        if scroll:
            operation = "scroll"

        marker = CONTROL / "scrolled"
        if action == "rows-cancel":
            marker.unlink(missing_ok=True)
            expected = "SKY_CUA_ACTION_OUTCOME_UNKNOWN" if js else "CuaActionOutcomeUnknown"

        def dispatch() -> Payload:
            if action == "rows-cancel":
                if js:
                    return self.cell(
                        label,
                        f"""
                    const fs = await import('node:fs');
                    const interrupt = new AbortController();
                    const timer = setInterval(() => {{
                        if (fs.existsSync({json.dumps(str(marker))})) interrupt.abort();
                    }}, 4);
                    try {{
                        show(await sky.scroll({{observation:shot.observation,...{json.dumps(pixels)},
                            direction:'down',background_only:true}}, {{signal:interrupt.signal}})
                            .catch(e=>({{code:e.code,message:e.message,retry:e.retry}})));
                    }} finally {{ clearInterval(timer); }}
                    """,
                    )
                client = self.desktop.client
                cancellation.submit(
                    client,
                    shot,
                    "desktop_scroll",
                    element_index=index,
                    direction="down",
                    background_only=True,
                )
                wait_for(marker.is_file, "scroll before interruption")
                cancellation.interrupt(client, "cancel")
                return cancellation.response(client)
            if js:
                method, fields = {
                    "activate": ("activate_window", {}),
                    "click": ("click", pixels),
                    "secondary_click": ("perform_secondary_action", pixels),
                    "drag": (
                        "drag",
                        {
                            "from_x": pixels["x"],
                            "from_y": pixels["y"],
                            "to_x": pixels["x"] + 24,
                            "to_y": pixels["y"],
                        },
                    ),
                    "hover": ("move", pixels),
                    "scroll": ("scroll", {**pixels, "direction": direction}),
                    "chord": ("press_key", {"key": "Cmd+Shift+k"}),
                    "stale": ("set_value", {"element_index": slider, "value": "95"}),
                    "slider": ("set_value", {"element_index": slider, "value": str(level)}),
                }[operation]
                return self.cell(
                    label,
                    f"""show(await sky.{method}({{observation:shot.observation,
                    ...{json.dumps({**fields, **policy})}}}).catch(e=>({{code:e.code,message:e.message,retry:e.retry}})))""",
                )
            tool, fields = {
                "activate": ("activate_window", {"window_id": str(self.target)}),
                "click": (
                    "desktop_pointer",
                    {
                        **fences,
                        "operation": "click",
                        "element_index": index,
                        # The ordinary click must return before the app's delayed raise.
                        "include_observation": strict,
                    },
                ),
                "secondary_click": (
                    "desktop_pointer",
                    {**fences, "operation": "secondary_click", "element_index": index},
                ),
                "drag": (
                    "desktop_pointer",
                    {
                        **fences,
                        "operation": "drag",
                        "from_x": pixels["x"],
                        "from_y": pixels["y"],
                        "to_x": pixels["x"] + 24,
                        "to_y": pixels["y"],
                    },
                ),
                "focus": (
                    "desktop_semantic",
                    {**fences, "operation": "focus", "element_index": index},
                ),
                "scroll": (
                    "desktop_scroll",
                    {
                        **fences,
                        "direction": direction,
                        "element_index": index,
                    },
                ),
                "chord": (
                    "desktop_keyboard",
                    {**fences, "operation": "press_key", "key": "Cmd+Shift+k"},
                ),
                "stale": ("desktop_set_value", {**fences, "element_index": slider, "value": "95"}),
                "slider": (
                    "desktop_set_value",
                    {**fences, "element_index": slider, "value": str(level)},
                ),
            }[operation]
            return self.desktop.call(tool, expected_error=expected, **fields, **policy)

        # Observing the target itself acquires a hold. Drop it to measure
        # only what the following action asks the power service to do.
        peer = service_pid()
        self.desktop.call("session_presence", operation="release")
        presence.record(label + "-before", peer, [])
        initial = values()
        offsets = values("offsets")
        before = sample(*point)
        save(label + "-setup", {"before": before, "point": point, "shield": self.shield})
        if foreground:
            assert before["front"] == before["hit"] == self.pid
            order = []
        else:
            order = fixture_order(before, self.shield, self.sibling, self.target)
            assert before["front"] == before["hit"] == self.shield
        assert before["buttons"] == 0
        start = time.time()
        result = dispatch()
        returned = time.time()
        time.sleep(2.2)
        after = sample(*point)
        state = values()
        final = values("offsets")
        presence.record(label, peer, [] if strict else [presence.DISPLAY, presence.SYSTEM])
        # A refusal can return between two ticks. Bracket it with the last
        # pre-dispatch sample and continuous key/input callbacks in both apps.
        shield = lines(EVIDENCE / "Shield.log")
        baseline = next(row for row in reversed(shield) if "order" in row and row["time"] <= start)
        ticks = [baseline, *(row for row in shield if "order" in row and row["time"] > start)]
        callbacks = [
            row
            for row in [*lines(EVIDENCE / "Background.log"), *shield]
            if "order" not in row and row["time"] >= start
        ]
        save(
            label,
            {
                "start": start,
                "returned": returned,
                "before": before,
                "after": after,
                "callbacks": callbacks,
                "result": result,
                "state": state,
                "ticks": ticks,
                "offsets": [offsets, final],
            },
        )
        verify_sampling(ticks, baseline["time"], returned)
        assert ticks[-1]["time"] >= returned + 2
        assert after["buttons"] == 0
        if expected:
            assert result["code"] == expected and result["message"], result
            if js:
                assert result["retry"] == "never"
        else:
            assert result.get("success"), result
        if scroll and action not in ("rows-top", "rows-shift"):
            moved = int(pane == "Neighbor")
            assert [i for i, value in enumerate(final) if offsets[i] != value] == [moved]
            assert (final[moved] > offsets[moved]) == (direction == "down")
            assert state == initial
            assert all(e["window"] == self.target for e in callbacks if "scroll" in e)
            if direct:
                assert "AccessibilityScroll" in {d["code"] for d in result["diagnostics"]}
                assert final[moved] - offsets[moved] == 30
            elif not strict:
                if foreground:
                    assert any("input" in e and e["window"] == self.target for e in callbacks)
                report.record(label, "TARGET ONLY")
                return
            assert len(callbacks) == 1
            event = callbacks[0]
            assert event["scroll"] == pane and event["offset"] == final[moved]
            assert event["shieldKey"]
            assert event["desktop"] == {
                "order": order,
                "front": self.shield,
                "buttons": 0,
                "pointer": before["pointer"],
                "modifiers": 0,
            }
        else:
            assert final == offsets
        if strict or direct or level is not None:
            for t in ticks:
                assert t["key"] == self.cover and t["active"] and t["front"] == self.shield, t
                assert (
                    t["order"] == order
                    and t["buttons"] == t["modifiers"] == 0
                    and t["pointer"] == before["pointer"]
                ), t
            assert after["front"] == after["hit"] == self.shield
            assert after["pointer"] == before["pointer"]
            for window in order:
                assert window_state(before, window) == window_state(after, window)
            if level is not None:
                assert initial[0] != level
                initial[0] = 79 if action == "normalized" else level
                assert (
                    len(callbacks) == 1
                    and callbacks[0]["requested"] == level
                    and callbacks[0]["slider"] == initial[0]
                    and callbacks[0]["window"] == self.target
                ), callbacks
            elif scroll and action != "rows-shift":
                if action == "rows-top":
                    assert not callbacks
                    assert "Nothing was scrolled" in result["message"]
            else:
                assert not callbacks, callbacks
            assert state == initial
            if action == "rows-cancel":
                disposition = f"{expected}, ONE SCROLL, NO REPLAY"
            elif scroll and not expected:
                disposition = "VERIFIED SCROLL" if callbacks else "BOUNDARY, ZERO CALLBACKS"
            elif action == "normalized":
                disposition = f"{expected}, ONE NORMALIZED VALUE, NO REPLAY"
            elif level is not None:
                disposition = "ONE VERIFIED VALUE CHANGE"
            else:
                disposition = f"{expected}, ZERO CALLBACKS"
        elif action == "scroll":
            assert after["front"] == after["hit"] == self.pid
            assert after["pointer"] == list(point)
            assert "BackgroundScrollUnavailable" in {d["code"] for d in result["diagnostics"]}
            assert [e["window"] for e in callbacks if e.get("wheel")] == [self.target]
            disposition = "FOREGROUND WHEEL FALLBACK"
        elif action == "click":
            assert [e["press"] for e in callbacks if "press" in e] == [self.target]
            assert any(e.get("raise") == self.target and e["time"] > returned for e in callbacks)
            assert ticks[-1]["order"].index(self.target) < ticks[-1]["order"].index(self.sibling)
            observed = self.desktop.observe(self.target)
            assert any(d["code"] == "WindowOrderChanged" for d in observed["diagnostics"]), (
                observed["diagnostics"]
            )
            disposition = "DELAYED RAISE DETECTED"
        else:
            assert action == "hover" and after["front"] == self.pid and after["hit"] == self.pid
            assert after["pointer"] == list(point) != before["pointer"]
            assert any(e.get("window") == self.target and "input" in e for e in callbacks)
            disposition = "FOREGROUND + POINTER"
        report.record(label, disposition)


report = Results()


def run_background_only(suite: str) -> None:
    install()
    restart_service()
    env = environment()
    env["SKY_CUA_PRESENCE_ENABLED"] = "1"
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed service")
        assert start_service("cua") == peer
        with (
            closing(installed_client(env)) as client,
            installed_repl(
                LAUNCHER.parent / "node_repl", INSTALL / "bin/node", RUNTIME, env
            ) as cell,
        ):
            desktop = Desktop(client, env)
            tools = {
                t["name"]
                for t in client.tools_list()
                if t["inputSchema"]["properties"].get("background_only", {}).get("type")
                == "boolean"
            }
            assert tools == {
                "activate_window",
                "desktop_keyboard",
                "desktop_pointer",
                "desktop_action",
                "desktop_semantic",
                "desktop_scroll",
                "desktop_toggle",
                "desktop_set_value",
            }, tools
            assert cell(
                "Initialize installed client",
                """
                const {sky} = await import('@heliasar/sky-cua');
                const show = v=>nodeRepl.write(JSON.stringify(v)); let shot; show(true);
            """,
            )
            if suite == "webkit_foreground":
                from macos_qa.webkit_foreground import run_webkit_foreground

                run_webkit_foreground(desktop, cell, report)
            elif suite == "background_pointer":
                from macos_qa.strict_pointer import run_pages

                run_pages(desktop, cell, report)
            elif suite == "background_web":
                from macos_qa.strict_web import web_rows

                web_rows(desktop, cell, report)
            elif suite == "background_typing":
                from macos_qa.strict_typing import typing

                typing(desktop, cell, report)
            elif suite == "background_editor":
                editor_keys(desktop, cell, report)
            else:
                appkit(desktop, cell)
            assert service_pid() == peer


def appkit(desktop: Desktop, cell: Cell) -> None:
    with (
        fixture("Background", binary="Background") as pid,
        fixture("Shield", str(pid), binary="Background") as shield,
    ):
        target = desktop.window(pid, "Background")
        scene = Scene(
            desktop,
            cell,
            target,
            desktop.window(pid, "Peer"),
            desktop.window(shield, "Shield"),
            pid,
            shield,
        )
        assert cell(
            "Discover Mac actions",
            f"""
            const target = {{pid:{pid},window_id:'{target}'}};
            show((await sky.list_apps()).some(a=>a.pid===target.pid && a.windows.some(w=>w.window_id===target.window_id)))
        """,
        )
        desktop.observe(target)
        let_sharing_notice_pass()
        scene.covered()
        (CONTROL / "shield-pid").write_text(str(shield))
        assert values() == [10, 10, 10]
        for caller in ("mcp", "js"):
            for case in ("rows-top", "rows-down", "rows-up", "rows-shift", "rows-overlay"):
                scene.exercise(caller, case)
        for caller, level in (("mcp", 30), ("js", 50)):
            scene.exercise(caller, "slider", level=level)
            for case in (
                "click",
                "secondary_click",
                "drag",
                "chord",
                "scroll",
                "activate",
                "stale",
                "hover" if caller == "js" else "focus",
            ):
                scene.exercise(caller, case)
            scene.exercise(caller, "normalized", level=80)
            scene.exercise(caller, "slider", level=level + 5, strict=False)
        scene.exercise("mcp", "click", strict=False)
        scene.covered()
        scene.exercise("js", "hover", strict=False)
        for caller in ("mcp", "js"):
            scene.covered()
            scene.exercise(caller, "rows-cancel")
            scene.exercise(caller, "rows-control", strict=False)
            scene.exercise(caller, "rows-foreground", strict=False)
            scene.covered()
            scene.exercise(caller, "scroll", strict=False)
