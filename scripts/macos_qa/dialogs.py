"""Window identity checks using real AppKit dialogs and a disposable TextEdit file."""

import json
import os
import shutil
import signal
import subprocess
import time
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path

from live_desktop_smoke import appshot_action_fences
from macos_qa.delivery import Desktop, Payload, control, daemon, save
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    Results,
    process,
    sample,
    send_command,
    wait_for,
)

DIALOGS = BUILD / "Dialogs"


def inspect_ax(pid: int, label: str, *point: float, min_windows: int = 0) -> str:
    axes = ""

    def ready() -> bool:
        nonlocal axes
        axes = subprocess.check_output(
            [DIALOGS, "inspect", str(pid), *map(str, point)], text=True, timeout=5
        )
        (EVIDENCE / f"{label}.ax").write_text(axes)
        return axes.count("window AXWindow ") >= min_windows

    wait_for(ready, f"{min_windows} AX window roles")
    return axes


def inspect(desktop: Desktop, pid: int, owner: int, label: str, expected: set[int]) -> Payload:
    state = sample()
    save(label, state)
    assert state["front"] == pid, (label, state["front"], pid)
    if label == "tiny":
        assert any(
            w["pid"] == pid and w["layer"] == 0 and not w["title"] and w["bounds"]["Width"] < 100
            for w in state["windows"]
        )
    axes = inspect_ax(pid, label)
    if label == "modal":
        assert "AXFocusedWindow AXWindow AXDialog modal 1" in axes
    elif label in ("sheet", "partial"):
        assert "AXFocusedWindow AXSheet " in axes
    else:
        assert "AXFocusedWindow AXWindow AXStandardWindow " in axes
    if label in ("popover", "tiny", "rename"):
        assert "AXFocusedUIElement AXPopover " in axes
    listing = desktop.call("list_resources", surface="desktop", resource="windows")
    windows = {int(w["window_id"]): w for w in listing["windows"] if w["pid"] == pid}
    focus = [key for key, w in windows.items() if w["focused"]]
    print(label, list(windows), focus, flush=True)
    assert windows.keys() == expected and focus == [owner]
    shot = desktop.observe(owner)
    source = desktop.runtime / "sky-cua/appshots" / shot["image"]["filename"]
    shutil.copyfile(source, EVIDENCE / (label + source.suffix))
    assert shot["elements"][0]["role"] == "window"
    assert sample()["front"] == pid
    return shot


def show(kind: str) -> None:
    command = CONTROL / "dialog"
    send_command(command, kind)
    wait_for(lambda: not command.exists(), kind)
    time.sleep(0.55)


def click(
    desktop: Desktop,
    shot: Payload,
    name: str,
    error: str | None = None,
    *,
    physical: bool = False,
    observe: bool = True,
) -> Payload:
    button = control(shot, "button", name)
    args = (
        desktop.point(shot, button)[1] if physical else {"element_index": button["element_index"]}
    )
    return desktop.call(
        "desktop_pointer",
        operation="click",
        expected_error=error,
        include_observation=observe,
        **appshot_action_fences(shot),
        **args,
    )


def recycled_row(pid: int) -> None:
    def details(shot: Payload, folder: str) -> Payload:
        button = control(shot, "button", "Details")
        parent = shot["elements"][button["parent_index"]]
        if parent["role"] == "custom":
            parent = shot["elements"][parent["parent_index"]]
        assert parent["role"] == "list_item" and parent["name"] == folder
        return button

    with daemon() as desktop:
        sibling = desktop.window(pid, "Revision sibling")
        before = desktop.observe(sibling)
        button = details(before, "Folder A")
        command = CONTROL / "command"
        send_command(command, "recycle-row")
        wait_for(lambda: not command.exists(), "row model replaced")
        click(desktop, before, "Details", "SnapshotStale")
        after = desktop.observe(sibling)
        same = details(after, "Folder B")
        assert same["bounds"] == button["bounds"]
        ledger = CONTROL / "row-ledger"
        assert not ledger.exists()
        click(desktop, after, "Details")
        wait_for(ledger.exists, "fresh Details callback")
        assert ledger.read_text() == "Folder B"


def pixel(desktop: Desktop, shot: Payload, x: float, y: float) -> list[int]:
    point = {"bounds": {"x": x, "y": y, "width": 1, "height": 1, "space": "desktop_logical"}}
    _, coords = desktop.point(shot, point)
    image = desktop.runtime / "sky-cua/appshots" / shot["image"]["filename"]
    return json.loads(
        subprocess.check_output(
            [DIALOGS, "pixel", image, str(int(coords["x"])), str(int(coords["y"]))], timeout=5
        )
    )


@contextmanager
def fixture(label: str) -> Iterator[tuple[Desktop, int, int, int]]:
    with (
        process(label, [str(DIALOGS), str(CONTROL / "dialog")]) as pid,
        daemon(model_width=380) as desktop,
    ):
        wait_for(
            lambda: any(w["pid"] == pid and w["title"] == "Owner" for w in sample()["windows"]),
            "fixture windows",
        )
        wait_for(lambda: sample()["front"] == pid, "fixture focus")
        time.sleep(0.5)
        owner = desktop.window(pid, "Owner")
        sibling = desktop.window(pid, "Sibling")
        yield desktop, pid, owner, sibling


def panels() -> None:
    with fixture("dialogs") as (desktop, pid, owner, sibling):
        pair = {owner, sibling}
        assert len(pair) == 2
        before = inspect(desktop, pid, owner, "before", pair)
        frame = before["bounds"]
        events = EVIDENCE / "dialogs.log"

        def pressed() -> list[str]:
            return events.read_text().splitlines()

        click(desktop, before, "Owner")
        wait_for(lambda: pressed() == ["Owner"], "initial button")
        sibling_shot = desktop.observe(sibling)
        assert sibling_shot["bounds"] != frame
        (x, y), _ = desktop.point(sibling_shot, control(sibling_shot, "button", "Sibling"))
        red, green, blue = pixel(desktop, sibling_shot, x, y - 45)
        assert green > max(red, blue) + 100
        click(desktop, sibling_shot, "Sibling")
        wait_for(lambda: pressed() == ["Owner", "Sibling"], "independent sibling")
        pending = desktop.observe(owner)
        show("move")
        click(desktop, pending, "Owner", "SnapshotStale", physical=True)
        desktop.call(
            "desktop_keyboard", operation="press_key", key="Enter", **appshot_action_fences(pending)
        )
        wait_for(lambda: pressed() == ["Owner", "Sibling", "Owner"], "moved document key")
        frame = desktop.observe(owner)["bounds"]
        for kind in ("sheet", "popover", "modal", "tiny"):
            pending = desktop.observe(owner)
            show(kind)
            click(desktop, pending, "Owner", "SnapshotStale")
            target = desktop.window(pid, kind) if kind == "modal" else owner
            shot = inspect(desktop, pid, target, kind, pair | {target})
            if kind != "modal":
                role = "dialog" if kind == "sheet" else "popover"
                assert any(e["role"] == role for e in shot["elements"])
            button = control(shot, "button", kind)
            assert button["bounds"]["space"] == "stream_pixels"
            (x, y), _ = desktop.point(shot, button)
            color = pixel(desktop, shot, x, y - 45)
            print(kind, x, y, color, flush=True)
            assert color[0] > 180 and color[2] > 180 and color[1] < 80, color
            if kind == "popover":
                (right, _), _ = desktop.point(shot, button, offset=(1.0, 0.5))
                assert shot["elements"][0]["bounds"]["x"] > 0
                assert right < frame["x"]
                assert "offscreen" not in button["state_flags"], button["state_flags"]
            if kind == "modal":
                click(desktop, desktop.observe(sibling), "Sibling", "ActionRequiresPhysicalInput")
            click(desktop, desktop.observe(owner), "Owner", "ActionRequiresPhysicalInput")
            pending = desktop.observe(target)
            previous = pressed()
            if kind == "sheet":
                show("overlap")
                listing = desktop.call("list_resources", surface="desktop", resource="windows")
                twins = [w for w in listing["windows"] if w["pid"] == pid and w["title"] == "Owner"]
                assert len(twins) == 2 and not any(w["focused"] for w in twins)
                click(desktop, pending, kind, "SnapshotStale")
                show("separate")
                pending = desktop.observe(target)
                show("dismiss")
                show(kind)
                click(desktop, pending, kind, "SnapshotStale")
                pending = desktop.observe(target)
            # A newer observation would refuse the replay before its identity is checked.
            click(desktop, pending, kind, physical=kind == "popover", observe=False)
            wait_for(lambda expected=[*previous, kind]: pressed() == expected, kind)
            time.sleep(0.55)
            click(
                desktop,
                pending,
                kind,
                "AppShotRequired" if kind == "modal" else "SnapshotStale",
                physical=kind == "popover",
            )
            after = inspect(desktop, pid, owner, "after-" + kind, pair)
            assert after["bounds"] == frame
            red, green, blue = pixel(desktop, after, frame["x"] + 200, frame["y"] + 200)
            assert blue > max(red, green) + 100
            assert not any(e.get("name") == kind for e in after["elements"])
            click(desktop, after, "Owner")
            wait_for(
                lambda expected=[*previous, kind, "Owner"]: pressed() == expected,
                "owner after dismissal",
            )
        assert pressed() == [
            "Owner",
            "Sibling",
            "Owner",
            "sheet",
            "Owner",
            "popover",
            "Owner",
            "modal",
            "Owner",
            "tiny",
            "Owner",
        ]


def dispatch(desktop: Desktop, shot: Payload, action: str, **args: object) -> Payload:
    # The daemon also accepts actions without the MCP selector constraint.
    from macos_qa.appshot import rpc

    request = {"action": action, "arguments": args, **appshot_action_fences(shot)}
    endpoint = Path(desktop.env["SKY_CUA_SERVICE_SOCKET_PATH"])
    return rpc(endpoint, "execute_action", request=request)["outcome"]


def dialog_scroll() -> None:
    with fixture("dialog-scroll") as (desktop, pid, owner, sibling):
        before = desktop.observe(owner)
        point, coords = desktop.point(before, control(before, "button", "Owner"))
        assert dispatch(desktop, before, "move", **coords)["success"]
        events = EVIDENCE / "dialog-scroll.log"
        for kind in ("modal", "popover"):
            show(kind)
            target = desktop.window(pid, kind) if kind == "modal" else owner
            if kind == "modal":
                # A first-capture notification can appear after the pointer
                # move. Restore only our own fixture before the first scroll.
                from macos_qa.cua import focus_owner

                state = sample()
                save("dialog-scroll-setup", state)
                if focus_owner(state["front"], pid, -1, None) == "system-prompt":
                    show("activate-modal")
                    wait_for(lambda: sample()["front"] == pid, "fixture focus before scroll")
                    wait_for(
                        lambda: (
                            "AXFocusedWindow AXWindow AXDialog modal 1"
                            in inspect_ax(pid, "scroll-modal")
                        ),
                        "modal key window after activation",
                    )
            shot = inspect(desktop, pid, target, kind, {owner, sibling, target})
            state = sample(*point)
            assert state["hit"] == pid and all(
                abs(x - y) < 2 for x, y in zip(point, state["pointer"], strict=True)
            )
            outcome = dispatch(desktop, shot, "scroll", direction="down")
            assert outcome["code"] == "ActionRequiresPhysicalInput", outcome["code"]
            show("dismiss")
            assert not events.read_text().strip()
        assert dispatch(desktop, shot, "scroll", direction="down")["code"] == "SnapshotStale"
        after = desktop.observe(owner)
        assert dispatch(desktop, after, "scroll", direction="down")["success"]
        wait_for(lambda: events.read_text().splitlines() == [f"wheel {owner}"], "owner wheel")


def edge_case(kind: str) -> None:
    with fixture(kind) as (desktop, pid, owner, sibling):
        events = EVIDENCE / (kind + ".log")
        pending = desktop.observe(owner)
        show(kind)
        if kind == "deep":
            # A 34-group path is inside the 64-edge AXParent budget. Prove the
            # same target is refused if its ancestry grows past it after capture.
            click(desktop, desktop.observe(owner), "Deep")
            wait_for(lambda: events.read_text().splitlines() == ["Deep"], "deep button press")
            observed = desktop.observe(owner)
            show("extend-depth")
            refused = click(desktop, observed, "Deep", "AccessibilityCoverageLimited")
            assert "AXParent ancestry" in refused["message"], refused
            show("dismiss")
            assert events.read_text().splitlines() == ["Deep"]
            return
        if kind == "partial":
            show("sheet")
            shot = inspect(desktop, pid, owner, kind, {owner, sibling})
            assert shot["bounds"]["x"] == 0 and shot["bounds"]["width"] == 485
            assert shot["elements"][0]["bounds"]["x"] < 0
            button = control(shot, "button", "sheet")
            assert button["bounds"]["space"] == "stream_pixels"
            (x, y), _ = desktop.point(shot, button)
            red, green, blue = pixel(desktop, shot, x, y - 45)
            assert red > 180 and blue > 180 and green < 80
            click(desktop, shot, "sheet", physical=True, observe=False)
            wait_for(lambda: events.read_text().splitlines() == ["sheet"], "clipped capture click")
            click(desktop, shot, "sheet", "SnapshotStale", physical=True)
            return

        axes = inspect_ax(pid, kind, min_windows=65 if kind == "many" else 2)
        if kind == "double":
            assert axes.count(" child AXPopover ") == 2, "two attached popovers"
            click(desktop, pending, "Owner", "SnapshotStale")
        assert "AXFocusedWindow AXWindow AXStandardWindow Sibling " in axes
        listing = desktop.call("list_resources", surface="desktop", resource="windows")
        windows = [w for w in listing["windows"] if w["pid"] == pid]
        if kind == "double":
            assert {int(w["window_id"]) for w in windows} == {owner, sibling}
        assert [int(w["window_id"]) for w in windows if w["focused"]] == [sibling], kind
        click(desktop, desktop.observe(sibling), "Sibling")
        wait_for(lambda: events.read_text().splitlines() == ["Sibling"], "independent sibling")


def rename() -> None:
    file = CONTROL / "Disposable.txt"
    file.write_text("Synthetic text\n")
    with daemon() as desktop:
        subprocess.run(["open", "-n", "-b", "com.apple.TextEdit", file], check=True, timeout=5)

        def documents() -> list[Payload]:
            return [
                w
                for w in sample()["windows"]
                if w["owner"] == "TextEdit" and "Disposable" in w["title"]
            ]

        wait_for(lambda: len(documents()) == 1, "TextEdit")
        pid = documents()[0]["pid"]
        try:
            owner = desktop.window(pid, "Disposable")
            before = inspect(desktop, pid, owner, "original", {owner})
            subprocess.run([DIALOGS, "rename", str(pid)], check=True, timeout=5)

            # TextEdit can resize the popover while the location picker loads.
            # Sample only after the same server window has settled.
            def settled() -> bool:
                def popovers() -> list[Payload]:
                    return [
                        w
                        for w in sample()["windows"]
                        if w["pid"] == pid and w["layer"] == 0 and not w["title"]
                    ]

                first = popovers()
                time.sleep(0.4)
                return len(first) == 1 and first == popovers()

            wait_for(settled, "stable TextEdit popover")
            desktop.call(
                "desktop_keyboard",
                operation="press_key",
                key="Escape",
                expected_error="SnapshotStale",
                appshot_id=before["appshot_id"],
            )
            shot = inspect(desktop, pid, owner, "rename", {owner})
            (popup,) = [e for e in shot["elements"] if e["role"] == "popover"]
            desktop.point(shot, popup, offset=(0.02, 0.5))
            assert shot["bounds"]["x"] <= before["bounds"]["x"]
            desktop.call(
                "desktop_keyboard",
                operation="type_text",
                text="Renamed.txt",
                appshot_id=shot["appshot_id"],
            )
            time.sleep(0.3)
            edited = desktop.observe(owner)
            assert any(e.get("value") == "Renamed.txt" for e in edited["elements"])
            desktop.call(
                "desktop_keyboard",
                operation="press_key",
                key="Enter",
                **appshot_action_fences(edited),
            )
            renamed = CONTROL / "Renamed.txt"
            wait_for(renamed.exists, "renamed file")
            assert not file.exists() and renamed.read_text() == "Synthetic text\n"
            time.sleep(0.55)
            after = inspect(desktop, pid, owner, "renamed", {owner})
            assert after["bounds"] == before["bounds"] and desktop.window(pid, "Renamed") == owner
            assert not any(e["role"] == "popover" for e in after["elements"])
        finally:
            os.kill(pid, signal.SIGTERM)


def run_dialogs(report: Results, missing: set[str]) -> None:
    report.check("dialog_scroll", dialog_scroll, ", ".join(sorted(missing)))
    for kind in ("deep", "partial", "double", "many"):
        report.check(kind, lambda k=kind: edge_case(k), ", ".join(sorted(missing)))
    report.check("dialogs", panels, ", ".join(sorted(missing)))
    report.check("rename", rename, ", ".join(sorted(missing)))

    if not missing:
        from macos_qa.attachments import check_cases

        with daemon(model_width=380) as desktop:
            check_cases(report, desktop)
