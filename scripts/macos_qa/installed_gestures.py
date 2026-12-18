"""Real Mac gestures through the installed MCP and JavaScript clients in Sky Box."""

from __future__ import annotations

import json
from contextlib import closing
from dataclasses import dataclass

from live_desktop_smoke import appshot_action_fences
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
from macos_qa.cancellation import interrupt, response, submit
from macos_qa.cua import start_service
from macos_qa.delivery import (
    Desktop,
    Payload,
    control,
    engine_app,
    save,
    window_state,
)
from macos_qa.gestures import (
    covered_stack,
    document_gestures,
    measure,
    track_input,
    verify_covered,
    verify_drop,
    verify_peers,
)
from macos_qa.overlay import lines
from macos_qa.packaging import Cell, installed_repl
from macos_qa.probes import (
    CONTROL,
    EVIDENCE,
    Results,
    bring_forward,
    fixture,
    process,
    sample,
    wait_for,
)


def command(value: str) -> None:
    marker = CONTROL / "Gestures"
    tmp = CONTROL / "command.tmp"
    tmp.write_text(value)
    tmp.replace(marker)
    wait_for(lambda: not marker.exists(), f"gesture fixture {value}", 3)


def states() -> list[list[bool]]:
    command("read")
    return json.loads((CONTROL / "gesture-state").read_text())


def events() -> list[Payload]:
    return [e for e in lines(EVIDENCE / "Gestures.log") if "event" in e]


def verify_callbacks(
    operation: str, owner: int, callbacks: list[Payload], state: list[list[bool]]
) -> None:
    expected, flags = {
        "move": (["entered"], [True, False, False]),
        "drag": (["down", "drag", "drop", "finished"], [False, False, True]),
        "secondary_click": (["secondary", "menu"], [False, True, False]),
    }[operation]
    assert all(e["window"] == owner for e in callbacks), callbacks
    assert [e["event"] for e in callbacks if e["event"] != "moved"] == expected, callbacks
    assert state == [flags, [False, False, False]], state
    point = {"entered": (120, 0), "down": (30, 1), "drop": (210, 0), "secondary": (60, 2)}
    for event in callbacks:
        if event["event"] in point:
            assert (event["x"], event["buttons"]) == point[event["event"]], event


@dataclass(frozen=True)
class Target:
    desktop: Desktop
    cell: Cell
    pid: int
    owner: int
    sibling: int
    cover: int

    def move(self, offset: float, *, strict: bool = False) -> Payload:
        # Only the JS facade exposes move. Use its own observation and stream pixels.
        policy = ", background_only: true" if strict else ""
        call = (
            f"await sky.move({{observation:shot.observation,x:b.x+b.width*{offset},y:b.y+b.height/2{policy}}})"
            + (".catch(e=>({code:e.code,message:e.message,retry:e.retry}))" if strict else "")
        )
        return self.cell(
            "Move on observed track",
            f"""
          {{
            const {{sky}} = await import('@heliasar/sky-cua');
            const target = {{pid:{self.pid}, window_id:'{self.owner}'}};
            const shot = await sky.get_app_state({{request_id:'track',target}});
            const matches = shot.appshot.semantic_projection.elements.filter(e=>e.name==='Gesture track');
            if (matches.length !== 1) throw Error('missing track');
            const b = matches[0].bounds;
            if (b.space !== 'stream_pixels') throw Error(JSON.stringify(b));
            const result = {call};
            nodeRepl.write(JSON.stringify(result));
          }}
        """,
        )

    def strict_refusal(self, label: str, operation: str) -> None:
        shot, points, args = track_input(self.desktop, self.owner, operation)
        before = sample(*points[0])
        stack = covered_stack(before, points, self.cover, self.sibling, self.owner)

        def dispatch() -> Payload:
            if operation == "move":
                return self.move(0.5, strict=True)
            return self.desktop.call(
                "desktop_pointer",
                operation=operation,
                expected_error="SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
                background_only=True,
                **appshot_action_fences(shot),
                **args,
            )

        result, after, trace = measure(label, points, before, dispatch)
        assert result.get("code") == "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE", result
        expected_reason = {
            "move": "hover",
            "drag": "covered drop",
            "secondary_click": "covered menu",
        }[operation]
        assert expected_reason in str(result.get("message", "")), result
        if operation == "move":
            assert result.get("retry") == "never", result
        verify_covered(trace, stack, before["pointer"], self.cover, len(points))
        verify_peers(before, after, self.sibling, self.cover)
        assert window_state(before, self.owner) == window_state(after, self.owner)

    def physical(self, label: str, operation: str, *, covered: bool) -> None:
        shot, points, args = track_input(self.desktop, self.owner, operation)
        before = sample(*points[0])
        if covered:
            covered_stack(before, points, self.cover, self.sibling, self.owner)
        else:
            assert before["front"] == before["hit"] == self.pid
        assert before["pointer"] != list(points[-1])

        def dispatch() -> Payload:
            if operation == "move":
                return self.move(0.5)
            if operation == "drag":
                args["duration_ms"] = 5000  # Accepted, fixed pacing on macOS.
            return self.desktop.call(
                "desktop_pointer", operation=operation, **appshot_action_fences(shot), **args
            )

        result, after, trace = measure(label, points, before, dispatch)
        assert result["success"] and "unverified" in result["message"], result
        codes = {entry["code"] for entry in result["diagnostics"]}
        assert "ProcessTargetedInput" not in codes
        assert ("ProcessTargetedInputUnavailable" in codes) == covered, codes
        assert after["front"] == after["hit"] == self.pid
        assert after["pointer"] == list(points[-1])
        verify_peers(before, after, self.sibling, self.cover)
        expected_button = {"move": 0, "drag": 1, "secondary_click": 2}[operation]
        for t in trace:
            assert t["buttons"] in (0, expected_button) and t["front"] in (self.pid, self.cover), t
            if not covered:
                assert t["front"] == self.pid and t["order"][0] == self.owner, t
            if t["time"] >= trace[-1]["time"] - 0.3:
                assert t["front"] == self.pid and t["order"][0] == self.owner, t
                assert t["hits"] == [self.pid] * len(points), t
                assert t["buttons"] == 0 and t["pointer"] == after["pointer"], t
        if operation == "drag":
            assert any(t["buttons"] == 1 for t in trace)

    def window_drag(self, mode: str) -> None:
        command("reset")
        bring_forward("Gestures", self.pid)
        self.move(0.2)
        if mode == "blocked":
            command("block")
            shot, points, args = track_input(self.desktop, self.owner, "drag")
        else:
            shot = self.desktop.observe(self.owner)
            frame = shot["bounds"]
            # Start inside the observed title bar or two points inside the
            # right resize edge. Both requests travel 60 points left.
            x, y = (0.5, 12 / frame["height"]) if mode == "title" else (1 - 2 / frame["width"], 0.5)
            start, src = self.desktop.point(shot, shot, offset=(x, y))
            end, dst = self.desktop.point(shot, shot, offset=(x - 60 / frame["width"], y))
            points = [start, end]
            args = {"from_x": src["x"], "from_y": src["y"], "to_x": dst["x"], "to_y": dst["y"]}

        before = sample(*points[0])
        initial = window_state(before, self.owner)["bounds"]
        if mode == "blocked":
            panel = next(w for w in before["windows"] if w["title"] == "Drag obstruction")
            rect = panel["bounds"]
            assert panel["pid"] == self.pid and panel["layer"] > 0
            assert points[0][0] < rect["X"] <= points[1][0] < rect["X"] + rect["Width"]
            assert rect["Y"] <= points[1][1] < rect["Y"] + rect["Height"]
        prior = len(events())

        def dispatch() -> Payload:
            return self.desktop.call(
                "desktop_pointer",
                operation="drag",
                **appshot_action_fences(shot),
                **args,
                expected_error="SnapshotStale" if mode == "blocked" else None,
            )

        result, after, trace = measure("native-" + mode, points, before, dispatch, hit_test=False)
        assert not events()[prior:]
        verify_peers(before, after, self.sibling, self.cover)
        assert all(t["front"] == self.pid and t["order"][0] == self.owner for t in trace)
        expected = initial.copy()
        if mode == "blocked":
            assert all(t["pointer"] == before["pointer"] and not t["buttons"] for t in trace)
            command("unblock")
        else:
            assert result["success"] and "unverified" in result["message"], result
            assert after["pointer"] == list(points[-1]) and any(t["buttons"] == 1 for t in trace)
            expected["X" if mode == "title" else "Width"] -= 60
        assert window_state(after, self.owner)["bounds"] == expected

    def stale_drag(self) -> None:
        """A changed frame before dispatch must leave the pointer alone."""
        self.move(0.2)
        shot, points, args = track_input(self.desktop, self.owner, "drag")
        command("relocate")
        before = sample(*points[0])
        assert window_state(before, self.owner)["bounds"]["X"] != shot["bounds"]["x"]
        prior = len(events())
        self.desktop.call(
            "desktop_pointer",
            operation="drag",
            **appshot_action_fences(shot),
            **args,
            expected_error="SnapshotStale",
        )
        after = sample(*points[0])
        assert events()[prior:] == []
        assert before["buttons"] == after["buttons"] == 0
        assert before["pointer"] == after["pointer"]
        verify_peers(before, after, self.sibling, self.cover)

    def interrupt_native(self, mode: str) -> None:
        command("reset")
        bring_forward("Gestures", self.pid)
        self.move(0.2)
        shot, points, args = track_input(self.desktop, self.owner, "drag")
        before = sample(*points[0])
        prior = len(events())
        if mode != "cancel":
            command(mode)

        def dispatch() -> Payload:
            submit(self.desktop.client, shot, "desktop_pointer", operation="drag", **args)
            if mode == "cancel":
                wait_for(
                    lambda: any(e["event"] == "drag" for e in events()[prior:]),
                    "AppKit drag started",
                )
                interrupt(self.desktop.client, mode)
            return response(self.desktop.client)

        result, after, trace = measure("native-" + mode, points, before, dispatch, hit_test=False)
        assert result["code"] == "CuaActionOutcomeUnknown", result
        callbacks = events()[prior:]
        assert all(e["window"] == self.owner for e in callbacks), callbacks
        assert callbacks[0]["event"] == "down" and callbacks[0]["buttons"] == 1
        assert any(t["buttons"] == 1 for t in trace)
        assert all(t["buttons"] == 0 for t in trace if t["time"] >= trace[-1]["time"] - 0.3)
        verify_peers(before, after, self.sibling, self.cover)
        if mode == "cancel":
            # The destination starts 150 points after the press. The native
            # session must end empty before the pointer ever reaches it.
            assert [e["event"] for e in callbacks] == ["down", "drag", "cancelled"], callbacks
            assert callbacks[-1]["buttons"] == 0 and callbacks[-1]["pointer"] == after["pointer"]
            x, y = points[0]
            assert x < after["pointer"][0] < x + 150 and after["pointer"][1] == y
            assert all(t["pointer"][0] < x + 150 for t in trace), trace
            assert not states()[0][2]
            return
        assert after["pointer"] == list(points[0])
        if mode == "close":
            assert not any(w["id"] == self.owner for w in after["windows"])
            assert len(callbacks) == 1, callbacks
        else:
            assert [e["event"] for e in callbacks] == ["down", "up"], callbacks
            assert callbacks[1]["buttons"] == 0
            moved = (
                window_state(after, self.owner)["bounds"]["X"]
                - window_state(before, self.owner)["bounds"]["X"]
            )
            assert moved == 60


def native_cases(desktop: Desktop, cell: Cell, report: Results) -> None:
    with fixture("Gestures") as pid, fixture("Cover", "full", str(pid), "gestures") as cover:
        target = Target(
            desktop,
            cell,
            pid,
            desktop.window(pid, "Gesture target"),
            desktop.window(pid, "Gesture sibling"),
            cover,
        )
        for covered in (False, True):
            for operation in ("move", "drag", "secondary_click"):
                label = f"native-{'covered' if covered else 'reference'}-{operation}"
                command("reset")
                bring_forward("Gestures", pid)
                # Activating a window under a stationary pointer can itself enter
                # a tracking area. Start outside both tracking areas every time.
                target.move(0.2)
                if covered:
                    bring_forward("Gestures", pid, "sibling")
                    bring_forward("Cover", cover, "full")
                assert states() == [[False] * 3] * 2
                if covered:
                    strict_prior = len(events())
                    target.strict_refusal(f"native-strict-{operation}", operation)
                    assert events()[strict_prior:] == [], events()[strict_prior:]
                    assert states() == [[False] * 3] * 2
                    report.record(f"native-strict-{operation}", "REFUSED")
                prior = len(events())
                target.physical(label, operation, covered=covered)
                callbacks = events()[prior:]
                state = states()
                save(label + "-callbacks", {"events": callbacks, "state": state})
                verify_callbacks(operation, target.owner, callbacks, state)
                if operation == "secondary_click":
                    command("dismiss")
                    wait_for(lambda: states() == [[False] * 3] * 2, "menu dismissal")
                    assert [e["event"] for e in events()[prior:]].count("dismissed") == 1
                else:
                    # Preserve a fresh, hash-checked AppShot of the resulting indicator or token.
                    track_input(desktop, target.owner, operation)
                report.record(label, "ACTIVATED + POINTER" if covered else "FOREGROUND")
        for mode in ("blocked", "title", "resize"):
            target.window_drag(mode)
            report.record("native-" + mode, "REFUSED" if mode == "blocked" else "FOREGROUND")
        target.stale_drag()
        report.record("native-stale", "REFUSED")
        for mode in ("cancel", "shift", "close"):
            target.interrupt_native(mode)
            report.record("native-" + mode, "INTERRUPTED + RELEASED")


def cancel_page_drag(target: Target) -> None:
    desktop = target.desktop
    shot, points, args = track_input(desktop, target.owner, "drag", drag_start=0.25)
    before = sample(*points[0])
    stack = covered_stack(before, points, target.cover, target.sibling, target.owner)

    def dispatch() -> Payload:
        submit(desktop.client, shot, "desktop_pointer", operation="drag", **args)
        wait_for(
            lambda: window_state(sample(), target.owner)["title"] == "SkyTarget hold cancel",
            "document's trusted mouse-down",
            2,
        )
        interrupt(desktop.client, "cancel")
        return response(desktop.client)

    result, after, trace = measure("electron-cancel", points, before, dispatch)
    assert result["code"] == "CuaActionOutcomeUnknown", result
    assert window_state(after, target.owner)["title"] == "SkyTarget released cancel"
    verify_covered(trace, stack, before["pointer"], target.cover, 2)
    verify_peers(before, after, target.sibling, target.cover)


def page_cases(desktop: Desktop, cell: Cell, report: Results, engine: str) -> None:
    with engine_app(engine) as pid, fixture("Cover", "partial", str(pid), "gestures") as cover:
        bring_forward("Cover", cover, "partial")
        owner = desktop.window(pid, "SkyTarget clicks=0 backs=0")
        sibling = desktop.window(pid, "SkySibling clicks=0 backs=0")
        target = Target(desktop, cell, pid, owner, sibling, cover)
        wait_for(
            lambda: any(
                e.get("name") == "Gesture track" for e in desktop.observe(owner)["elements"]
            ),
            "renderer ready before full cover",
        )
        bring_forward("Cover", cover, "full")
        document_gestures(report, desktop, engine, owner, sibling, cover)
        if engine == "electron":
            cancel_page_drag(target)
            report.record("electron-mcp-cancel", "INTERRUPTED + RELEASED")
        target.strict_refusal(engine + "-strict-move", "move")
        report.record(engine + "-strict-move", "REFUSED")
        target.physical(engine + "-covered-move", "move", covered=True)
        assert window_state(sample(), owner)["title"] == "SkyTarget hover 120"
        shown = desktop.observe(owner)
        control(shown, "image", "Hover 1")
        report.record(engine + "-covered-move", "ACTIVATED + POINTER")

        # Dismiss via the real page control. The handler also returns the token
        # to its initial position, retaining counters for the foreground trial.
        dismiss = control(shown, "menu_item", "Inspect token")
        _, point = desktop.point(shown, dismiss)
        desktop.call(
            "desktop_pointer",
            operation="click",
            x=point["x"],
            y=point["y"],
            **appshot_action_fences(shown),
        )
        wait_for(
            lambda: window_state(sample(), owner)["title"] == "SkyTarget dismissed 1",
            "page menu dismissal",
        )
        reset = desktop.observe(owner)
        assert not any(e.get("name") in {"Inspect token", "Hover 1"} for e in reset["elements"])
        for operation, change in (
            ("move", "hover 120"),
            ("drag", "drop 2 left=180 up=210"),
            ("secondary_click", "menu 2 at 60"),
        ):
            label = engine + "-reference-" + operation
            target.physical(label, operation, covered=False)
            assert window_state(sample(), owner)["title"] == "SkyTarget " + change
            shown = desktop.observe(owner)
            track = control(shown, "group", "Gesture track")
            desktop.point(shown, track)
            if operation == "move":
                control(shown, "image", "Hover 2")
            elif operation == "drag":
                verify_drop(track["bounds"], control(shown, "image", "Drag token")["bounds"])
            else:
                control(shown, "menu_item", "Inspect token")
            report.record(label, "FOREGROUND")


def run_gestures() -> None:
    install()
    restart_service()
    env = environment()
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed gesture service")
        assert start_service("cua") == peer
        with (
            closing(installed_client(env)) as client,
            installed_repl(
                LAUNCHER.parent / "node_repl", INSTALL / "bin/node", RUNTIME, env
            ) as cell,
        ):
            desktop = Desktop(client, env)
            report = Results()
            native_cases(desktop, cell, report)
            for engine in ("chromium", "electron"):
                page_cases(desktop, cell, report, engine)
            assert service_pid() == peer
