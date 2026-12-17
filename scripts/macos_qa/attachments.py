"""Overlapping AppKit attachments and independent panels in the disposable guest."""

import json
from collections.abc import Iterator
from contextlib import closing, contextmanager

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
from macos_qa.cua import CAPTURE, action, start_service
from macos_qa.delivery import Desktop, Payload, control, coordinates, save
from macos_qa.dialogs import DIALOGS, click, dispatch, inspect_ax, pixel, show
from macos_qa.packaging import Cell, installed_repl
from macos_qa.probes import CONTROL, Results, process, sample, send_command, wait_for


def readback() -> Payload:
    result = CONTROL / "readback"
    result.unlink(missing_ok=True)
    send_command(CONTROL / "dialog", "read")
    wait_for(result.is_file, "independent AppKit field and input log")
    return json.loads(result.read_text())


@contextmanager
def tracked(desktop: Desktop, label: str) -> Iterator[tuple[int, int, int]]:
    with process(label, [str(DIALOGS), str(CONTROL / "dialog"), "track"]) as pid:
        wait_for(
            lambda: (
                {"Owner", "Sibling"} <= {w["title"] for w in sample()["windows"] if w["pid"] == pid}
            ),
            "fixture windows",
        )
        wait_for(lambda: sample()["front"] == pid, "fixture focus")
        owner = desktop.window(pid, "Owner")
        sibling = desktop.window(pid, "Sibling")
        assert owner != sibling
        try:
            yield pid, owner, sibling
        finally:
            save(label + "-readback", readback())


def axes(pid: int, label: str, *point: float) -> str:
    save(label, sample(*point))
    return inspect_ax(pid, label, *point)


def windows(desktop: Desktop, pid: int) -> set[int]:
    listing = desktop.call("list_resources", surface="desktop", resource="windows")
    return {int(w["window_id"]) for w in listing["windows"] if w["pid"] == pid}


def pair(desktop: Desktop) -> None:
    with tracked(desktop, "pair") as (pid, owner, sibling):
        show("pair")
        tree = axes(pid, "pair")
        assert tree.count(" anchored AXPopover ") == 2
        front, rear = sorted(
            (
                w["bounds"]
                for w in sample()["windows"]
                if w["pid"] == pid and w["id"] not in (owner, sibling)
            ),
            key=lambda rect: rect["X"],
        )
        assert front["Y"] == rear["Y"] and front["X"] < rear["X"] < front["X"] + front["Width"]
        assert windows(desktop, pid) == {owner, sibling}
        shot = desktop.observe(owner)
        for name in ("Front", "Rear"):
            button = control(shot, "button", name)
            (x, y), _ = desktop.point(shot, button)
            color = pixel(desktop, shot, x, y + 30)
            print(name, x, y, color, flush=True)
            red, green, blue = color
            assert blue > 180
            if name == "Front":
                assert red > 180 and green < 90
                (right, _), _ = desktop.point(shot, button, offset=(1, 0.5))
                assert right < next(
                    w["bounds"]["X"] for w in sample()["windows"] if w["id"] == owner
                )
            else:
                assert red < 90 and green > 180
        assert all(e.get("name") != "Sibling" for e in shot["elements"])
        assert "AXFocusedUIElement AXPopover " in tree
        before = readback()
        for name in ("Rear", "Owner"):
            click(desktop, shot, name, "ActionRequiresPhysicalInput")
            click(desktop, shot, name, "ActionRequiresPhysicalInput", physical=True)
        assert before == readback()
        click(desktop, shot, "Front")
        wait_for(lambda: readback()["presses"] == ["Front"], "one AX press")
        shot = desktop.observe(owner)
        desktop.call(
            "desktop_keyboard", operation="type_text", text="M", **appshot_action_fences(shot)
        )
        # CGEvent delivery can finish after the service returns.
        expected = {**before["values"], "Front": "M"}
        wait_for(lambda: readback()["values"] == expected, "text reached the front popover")
        state = readback()
        assert state["values"] == expected and state["presses"] == ["Front"], state
        pending = desktop.observe(owner)
        show("focus-rear")
        axes(pid, "rear-active")
        blocked_inputs(desktop, pending, "Front", "SnapshotStale")
        fresh = desktop.observe(owner)
        click(desktop, fresh, "Rear")
        assert readback()["presses"] == [*state["presses"], "Rear"]
        pending = desktop.observe(owner)
        show("sibling")
        blocked_inputs(desktop, pending, "Rear", "SnapshotStale")
        blocked_inputs(desktop, desktop.observe(owner), "Rear", "ActionRequiresPhysicalInput")
        click(desktop, desktop.observe(sibling), "Sibling")
        assert readback()["presses"] == [*state["presses"], "Rear", "Sibling"]
        pending = desktop.observe(owner)
        show("move")
        blocked_inputs(desktop, pending, "Rear", "SnapshotStale")


def blocked_inputs(desktop: Desktop, shot: Payload, name: str, error: str) -> None:
    before = readback()
    click(desktop, shot, name, error)
    click(desktop, shot, name, error, physical=True)
    desktop.call(
        "desktop_keyboard",
        operation="type_text",
        text="X",
        expected_error=error,
        **appshot_action_fences(shot),
    )
    assert dispatch(desktop, shot, "scroll", direction="down")["code"] == error
    assert readback() == before


def late(desktop: Desktop) -> None:
    with tracked(desktop, "late") as (_, owner, _):
        show("late")
        shot = desktop.observe(owner)
        assert "Late" in readback()["values"], "group children were never requested"
        control(shot, "button", "Owner")
        assert "AccessibilityTreeTruncated" in {d["code"] for d in shot["diagnostics"]}
        assert not any(e.get("name") == "Late" or e["role"] == "popover" for e in shot["elements"])


def ambiguous(desktop: Desktop) -> None:
    with tracked(desktop, "twins") as (pid, owner, sibling):
        show("pair")
        pending = desktop.observe(owner)
        show("dismiss")
        show("twins")
        tree = axes(pid, "twins")
        assert tree.count(" anchored AXPopover ") == 2
        blocked_inputs(desktop, pending, "Front", "SnapshotStale")
        shot = desktop.observe(owner)
        frame = next(w["bounds"] for w in sample()["windows"] if w["id"] == owner)
        assert (shot["bounds"]["x"], shot["bounds"]["width"]) == (frame["X"], frame["Width"])
        assert not any(e.get("name") in {"Front", "Rear"} for e in shot["elements"])
        before = readback()
        desktop.call(
            "desktop_keyboard",
            operation="type_text",
            text="X",
            expected_error="SnapshotStale",
            **appshot_action_fences(shot),
        )
        desktop.call(
            "desktop_pointer",
            operation="click",
            x=40,
            y=40,
            expected_error="SnapshotStale",
            **appshot_action_fences(shot),
        )
        assert dispatch(desktop, shot, "scroll", direction="down")["code"] == "SnapshotStale"
        assert before == readback()
        click(desktop, desktop.observe(sibling), "Sibling")
        assert readback()["presses"] == ["Sibling"]
        assert windows(desktop, pid) == {owner, sibling}


def nested(desktop: Desktop) -> None:
    with tracked(desktop, "nested") as (pid, owner, sibling):
        show("large")
        show("sheet")
        pending = desktop.observe(owner)
        show("nested")
        tree = axes(pid, "nested")
        assert "AXFocusedWindow AXSheet " in tree
        assert "AXFocusedUIElement AXPopover " in tree and "AXFocusedUIElement AXSheet " in tree
        assert "AXFocusedUIElement AXButton - Anchor nested " in tree
        blocked_inputs(desktop, pending, "sheet", "SnapshotStale")
        shot = desktop.observe(owner)
        assert len(shot["elements"]) > 300
        click(desktop, shot, "sheet", "ActionRequiresPhysicalInput")
        click(desktop, shot, "nested")
        assert readback()["presses"] == ["nested"]
        for _ in range(3):
            click(desktop, desktop.observe(sibling), "Sibling")
        assert readback()["presses"] == ["nested", "Sibling", "Sibling", "Sibling"]


def panels(desktop: Desktop) -> None:
    with tracked(desktop, "panels") as (pid, owner, sibling):
        show("utility")
        utility = desktop.window(pid, "utility")
        assert len({owner, sibling, utility}) == 3
        assert "AXFocusedWindow AXWindow AXDialog utility 0" in axes(pid, "utility")
        click(desktop, desktop.observe(utility), "utility")
        click(desktop, desktop.observe(sibling), "Sibling")
        assert desktop.window(pid, "utility") == utility
        expected = ["utility", "Sibling"]
        assert readback()["presses"] == expected
        show("dismiss")
        pending = desktop.observe(owner)
        show("modal")
        modal = desktop.window(pid, "modal")
        assert len({owner, sibling, modal}) == 3
        assert "AXFocusedWindow AXWindow AXDialog modal 1" in axes(pid, "app-modal")
        blocked_inputs(desktop, pending, "Owner", "SnapshotStale")
        for window, name in [(owner, "Owner"), (sibling, "Sibling")]:
            blocked_inputs(desktop, desktop.observe(window), name, "ActionRequiresPhysicalInput")
        click(desktop, desktop.observe(modal), "modal")
        assert readback()["presses"] == [*expected, "modal"]
        assert not any(readback()["values"].values())


def javascript(desktop: Desktop, cell: Cell) -> None:
    with tracked(desktop, "javascript") as (pid, owner, sibling):
        windows = cell(
            "Find fixture",
            f"""
            const {{sky}}=await import('@heliasar/sky-cua');
            const show = value => nodeRepl.write(JSON.stringify(value));
            let shot;
            const app = (await sky.list_apps()).find(a=>a.pid==={pid});
            const target = app.windows.find(w=>w.window_id==='{owner}');
            show(app.windows);
            """,
        )
        assert {int(w["window_id"]) for w in windows} == {owner, sibling}

        def capture(label: str) -> Payload:
            result = cell(label, f"shot = await {CAPTURE}; show(shot);")
            save(label, result)
            assert result["observation"]["window_id"] == str(owner)
            assert result["ax_status"] == "available"
            return result

        def button(shot: Payload, name: str, *, verify_hit: bool = False) -> Payload:
            appshot = shot["appshot"]
            dims = shot["image"]["dimensions"]
            b = control(appshot["semantic_projection"], "button", name)["bounds"]
            assert b["space"] == "stream_pixels"
            point, coords = coordinates(appshot["bounds"], b, dims["width"], dims["height"])
            if verify_hit:
                tree = axes(pid, "replacement-hit", *point)
                assert "hit AXButton - sheet " in tree and "hit AXSheet " in tree
            return coords

        def refused(method: str, error: str, **fields: object) -> None:
            code = cell(
                method,
                f"show(await sky.{method}({{observation:shot.observation,...{json.dumps(fields)}}}).then(()=> 'sent',e=>e.code))",
            )
            assert code == error, code

        show("pair")
        shot = capture("js-pair")
        initial = readback()
        refused("click", "ActionRequiresPhysicalInput", **button(shot, "Rear"))
        assert readback() == initial
        action(cell, "type_text", text="J")
        state = readback()
        assert state["values"] == {**initial["values"], "Front": "J"}, state
        shot = capture("js-typed")
        action(cell, "click", **button(shot, "Front"))
        state = readback()
        assert state["presses"] == ["Front"] and state["values"]["Front"] == "J", state
        shot = capture("js-pending")
        show("sibling")
        refused("click", "SnapshotStale", **button(shot, "Front"))
        refused("type_text", "SnapshotStale", text="X")
        assert readback() == state
        show("dismiss")
        show("sheet")
        sheet = capture("js-sheet")
        show("dismiss")
        show("sheet")
        replacement = readback()
        refused("click", "SnapshotStale", **button(sheet, "sheet"))
        assert readback() == replacement
        shot = capture("js-replacement")
        action(cell, "click", "replacement", **button(shot, "sheet", verify_hit=True))
        final = readback()
        assert final["presses"] == ["Front", "sheet"], final
        assert final["values"] == {**state["values"], "sheet": ""}, final


def check_cases(report: Results, desktop: Desktop) -> None:
    for case in (pair, panels, ambiguous, nested, late):
        report.check(case.__name__, lambda test=case: test(desktop))


def installed(report: Results) -> None:
    install()
    restart_service()
    env = environment()
    env.update(SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH="380", SKY_CUA_MODEL_SUPPORTS_IMAGES="true")
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed dialog service")
        assert start_service("cua") == peer
        with (
            closing(installed_client(env)) as client,
            installed_repl(
                LAUNCHER.parent / "node_repl", INSTALL / "bin/node", RUNTIME, env
            ) as cell,
        ):
            desktop = Desktop(client, env)
            check_cases(report, desktop)
            report.check("javascript", lambda: javascript(desktop, cell))
            assert service_pid() == peer
