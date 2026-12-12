"""Independent readback for covered gestures in the disposable guest."""

import json
import time

from live_desktop_smoke import appshot_action_fences
from macos_qa.delivery import (
    Desktop,
    Payload,
    control,
    engine_button,
    fixture_order,
    save,
    verify_click,
    verify_trace,
    window_state,
)
from macos_qa.probes import EVIDENCE, Results, bring_forward, probe, sample, wait_for


def verify_drop(track: Payload, token: Payload) -> None:
    # AX can report scaled image pixels. The token must finish flush right.
    assert track["space"] == token["space"] in ("desktop_logical", "stream_pixels")
    assert 0 < token["width"] < track["width"]
    assert abs((track["x"] + track["width"]) - (token["x"] + token["width"])) <= 1


def verify_peers(before: Payload, after: Payload, sibling: int, cover: int) -> None:
    assert window_state(before, sibling) == window_state(after, sibling)
    assert [w for w in before["windows"] if w["pid"] == cover] == [
        w for w in after["windows"] if w["pid"] == cover
    ]


def covered_gestures(
    report: Results, desktop: Desktop, engine: str, window: int, sibling: int, cover: int
) -> None:
    # A Chromium PID alone does not establish a safe renderer destination.
    shot = desktop.observe(window)
    point, source = desktop.point(shot, control(shot, "group", "Gesture track"))
    _, native = desktop.point(shot, engine_button(shot, engine, True))
    before = sample(*point)
    assert before["front"] == before["hit"] == cover
    desktop.call(
        "desktop_pointer",
        operation="drag",
        **appshot_action_fences(shot),
        from_x=source["x"],
        from_y=source["y"],
        to_x=native["x"],
        to_y=native["y"],
        expected_error="ActionUnsupportedForEnvironment",
    )
    after = sample(*point)
    assert before["pointer"] == after["pointer"]
    assert after["front"] == after["hit"] == cover
    assert window_state(before, window) == window_state(after, window)
    verify_peers(before, after, sibling, cover)
    assert fixture_order(before, cover, sibling, window) == fixture_order(
        after, cover, sibling, window
    )
    report.record(engine + "-cross-document", "REFUSED")

    for operation, offset, change in (
        ("drag", 0.125, "drop 1 left=180 up=210"),
        ("secondary_click", 0.25, "menu 1 at 60"),
    ):
        label = f"{engine}-{operation}"
        shot = desktop.observe(window)
        track = control(shot, "group", "Gesture track")
        point, pixels = desktop.point(shot, track, offset=(offset, 0.5))
        before = sample(*point)
        save(label + "-before", before)
        previous = window_state(before, window)["title"]
        expected = "SkyTarget " + change
        stack = fixture_order(before, cover, sibling, window)
        assert before["front"] == before["hit"] == cover
        peer = window_state(before, sibling)["bounds"]
        assert peer["X"] <= point[0] < peer["X"] + peer["Width"]
        assert peer["Y"] <= point[1] < peer["Y"] + peer["Height"]
        args: Payload = pixels
        if operation == "drag":
            _, dest = desktop.point(shot, track, offset=(0.875, 0.5))
            args = {
                "from_x": pixels["x"],
                "from_y": pixels["y"],
                "to_x": dest["x"],
                "to_y": dest["y"],
            }
        start = time.time()
        try:
            result = desktop.call(
                "desktop_pointer", operation=operation, **appshot_action_fences(shot), **args
            )
            assert "Effect unverified" in result["message"]
            codes = {entry["code"] for entry in result["diagnostics"]}
            assert "ProcessTargetedInput" in codes and not codes & {
                "ProcessTargetedInputUnavailable",
                "WindowOrderChanged",
            }, result
        finally:
            returned = time.time()
            time.sleep(0.5)
            after = sample(*point)
            save(label + "-after", after)
        log = (EVIDENCE / "Cover.log").read_text()
        assert '"down"' not in log
        trace = [json.loads(line) for line in log.splitlines() if '"order"' in line]
        during = [tick for tick in trace if tick["time"] >= start]
        save(label + "-during", during)
        verify_trace(during, stack, before["pointer"], returned=returned, settling=returned)
        assert all(tick["buttons"] == 0 for tick in during)
        assert before["buttons"] == after["buttons"] == 0
        verify_click(before, after, window, sibling, cover, previous, expected)
        report.record(label, "BACKGROUND")

    # Occluded renderers can defer painting and AX updates. After recording
    # every covered sample, expose a strip to verify the resulting controls.
    bring_forward("Cover", cover, "partial")
    time.sleep(1)
    shown = desktop.observe(window)
    track = control(shown, "group", "Gesture track")
    desktop.point(shown, track)
    token = control(shown, "image", "Drag token")
    verify_drop(track["bounds"], token["bounds"])
    assert any(e.get("name") == "Inspect token" and e.get("bounds") for e in shown["elements"])
    bring_forward("Cover", cover, "full")
    if engine == "chromium":
        report.check("hover_fallback", lambda: hover_fallback(desktop, window, sibling, cover))
    if engine == "electron":
        report.check(
            "interrupted_drags", lambda: interrupted_drags(desktop, window, sibling, cover)
        )


def covered_key(desktop: Desktop, target: int, cover: int) -> None:
    bring_forward("Cover", cover)
    window = desktop.window(target, "Target 1")
    sibling = desktop.window(target, "Sibling 0")
    shot = desktop.observe(window)
    before = sample()
    result = desktop.call(
        "desktop_keyboard", operation="press_key", key="k", **appshot_action_fences(shot)
    )
    time.sleep(0.4)
    after = sample()
    save("key-before", before)
    save("key-after", after)
    assert "ProcessTargetedInput" in {entry["code"] for entry in result["diagnostics"]}
    assert before["front"] == after["front"] == cover and before["pointer"] == after["pointer"]
    assert window_state(after, window)["title"] == "Target key 2"
    verify_peers(before, after, sibling, cover)


def interrupted_drags(desktop: Desktop, window: int, sibling: int, cover: int) -> None:
    for kind, offset in (("cancel", 0.25), ("move", 0.375), ("close", 0.1875)):
        shot = desktop.observe(window)
        track = control(shot, "group", "Gesture track")
        point, start = desktop.point(shot, track, offset=(offset, 0.5))
        end, dest = desktop.point(shot, track, offset=(0.875, 0.5))
        before = sample(*point)
        save(kind + "-before", before)
        assert before["front"] == before["hit"] == cover
        if kind == "cancel":
            probe(
                "cancel_drag",
                GESTURE_WINDOW=str(window),
                GESTURE_POINT=json.dumps(
                    {"from_x": point[0], "from_y": point[1], "to_x": end[0], "to_y": end[1]}
                ),
            )
        else:
            desktop.call(
                "desktop_pointer",
                operation="drag",
                **appshot_action_fences(shot),
                from_x=start["x"],
                from_y=start["y"],
                to_x=dest["x"],
                to_y=dest["y"],
                expected_error="CuaActionOutcomeUnknown",
            )
        time.sleep(0.5)
        after = sample(*point)
        save(kind + "-after", after)
        assert before["pointer"] == after["pointer"]
        assert before["buttons"] == after["buttons"] == 0
        stack = fixture_order(before, cover, sibling, window)
        assert [w["id"] for w in after["windows"] if w["id"] in stack] == [
            wid for wid in stack if kind != "close" or wid != window
        ]
        assert after["front"] == after["hit"] == cover
        verify_peers(before, after, sibling, cover)
        if kind == "close":
            assert not any(w["id"] == window for w in after["windows"])
        else:
            target = window_state(after, window)
            assert target["title"] == "SkyTarget released " + kind, target
            if kind == "move":
                assert target["bounds"]["X"] == window_state(before, window)["bounds"]["X"] + 10


def hover_fallback(desktop: Desktop, window: int, sibling: int, cover: int) -> None:
    shot = desktop.observe(window)
    point, _ = desktop.point(shot, control(shot, "group", "Gesture track"))

    # The cover consumed the resize request, but the system-wide AX hit
    # can lag the window server. Wait for the precondition, never retry input.
    def covered() -> bool:
        state = sample(*point)
        save("hover-before", state)
        return state["front"] == state.get("hit") == cover

    wait_for(covered, "cover at hover point after resize", 3)
    before = sample(*point)
    save("hover-before", before)
    assert before["front"] == before["hit"] == cover
    assert before["pointer"] != list(point)
    probe(
        "covered_move",
        GESTURE_WINDOW=str(window),
        GESTURE_POINT=json.dumps({"x": point[0], "y": point[1]}),
    )
    time.sleep(0.5)
    after = sample(*point)
    save("hover-after", after)
    assert after["front"] == after["hit"] == window_state(after, window)["pid"]
    assert after["pointer"] == list(point)
    stack = fixture_order(before, cover, sibling, window)
    assert next(w["id"] for w in after["windows"] if w["id"] in stack) == window
    assert window_state(after, window)["title"] == "SkyTarget hover 120"
    verify_peers(before, after, sibling, cover)
