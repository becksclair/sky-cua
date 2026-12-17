"""Independent readback for covered gestures in the disposable guest."""

import json
import subprocess
import time
from collections.abc import Callable
from functools import partial
from itertools import pairwise

from live_desktop_smoke import appshot_action_fences
from macos_qa.delivery import (
    Desktop,
    Payload,
    control,
    engine_button,
    fixture_order,
    save,
    verify_click,
    window_state,
)
from macos_qa.overlay import lines
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    Results,
    bring_forward,
    probe,
    sample,
    wait_for,
)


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


Point = tuple[float, float]


def track_input(
    desktop: Desktop, window: int, operation: str, *, drag_start: float = 0.125
) -> tuple[Payload, list[Point], Payload]:
    shot = desktop.observe(window)
    track = control(shot, "group", "Gesture track")
    offset = {"drag": drag_start, "secondary_click": 0.25, "move": 0.5}[operation]
    point, source = desktop.point(shot, track, offset=(offset, 0.5))
    if operation != "drag":
        return shot, [point], source
    end, dest = desktop.point(shot, track, offset=(0.875, 0.5))
    return (
        shot,
        [point, end],
        {
            "from_x": source["x"],
            "from_y": source["y"],
            "to_x": dest["x"],
            "to_y": dest["y"],
        },
    )


def covered_stack(
    before: Payload, points: list[Point], cover: int, sibling: int, window: int
) -> list[int]:
    stack = fixture_order(before, cover, sibling, window)
    assert before["front"] == before["hit"] == cover
    peer = window_state(before, sibling)["bounds"]
    for x, y in points:
        assert sample(x, y)["hit"] == cover, "unrelated panel over the gesture path"
        assert peer["X"] <= x < peer["X"] + peer["Width"]
        assert peer["Y"] <= y < peer["Y"] + peer["Height"]
    return stack


def measure(
    label: str,
    points: list[Point],
    before: Payload,
    action: Callable[[], Payload],
    *,
    hit_test: bool = True,
) -> tuple[Payload, Payload, list[Payload]]:
    """One dispatch. The cover samples front/order/pointer and optionally AX hits."""
    save(label + "-before", before)
    watch = CONTROL / "gesture-points"
    cover = EVIDENCE / "Cover.log"
    armed = time.time()
    watch.write_text(json.dumps(points if hit_test else []))
    try:
        wait_for(
            lambda: any("hits" in t and t["time"] >= armed for t in lines(cover)),
            "gesture sampling",
        )
        start = time.time()
        result = action()
    finally:
        returned = time.time()
        time.sleep(0.5)
        after = sample(*points[0])
        watch.unlink()
        save(label + "-after", after)
        trace = lines(cover)
        assert not any("down" in tick for tick in trace), "input reached the cover"
        ticks = [t for t in trace if "hits" in t and t["time"] >= armed]
        save(label + "-during", ticks)
    # A refusal can return between two ticks. Bracket it with the last sample
    # from before the dispatch.
    baseline = next(t for t in reversed(ticks) if t["time"] <= start)
    during = [baseline, *(t for t in ticks if t["time"] > start)]
    verify_sampling(during, baseline["time"], returned)
    assert before["buttons"] == after["buttons"] == 0
    if before["front"] == after["front"]:
        # A resign and reactivation can both fall between timer ticks.
        assert not any(t.get("resigned") and t["time"] >= start for t in trace)
    save(
        label + "-outcome",
        {
            "start": start,
            "returned": returned,
            "result": result,
            "focus_changed": before["front"] != after["front"],
            "pointer_moved": before["pointer"] != after["pointer"],
            "stack_changed": during[0]["order"] != during[-1]["order"],
        },
    )
    return result, after, during


def verify_sampling(ticks: list[Payload], start: float, returned: float) -> None:
    assert ticks and ticks[0]["time"] <= returned, "missing in-call samples"
    assert ticks[-1]["time"] >= returned + 0.4, "incomplete settlement"
    times = [start, *(t["time"] for t in ticks)]
    assert all(0 <= b - a < 0.2 for a, b in pairwise(times)), "gap during gesture"


def verify_covered(
    during: list[Payload],
    stack: list[int],
    pointer: list[float],
    cover: int,
    endpoints: int,
) -> None:
    for tick in during:
        assert tick["active"] and tick["front"] == cover and tick["order"] == stack, tick
        assert tick["hits"] == [cover] * endpoints, tick
        assert tick["buttons"] == 0 and tick["pointer"] == pointer, tick


def document_gestures(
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

    for operation, change in (
        ("drag", "drop 1 left=180 up=210"),
        ("secondary_click", "menu 1 at 60"),
    ):
        label = f"{engine}-{operation}"
        shot, points, args = track_input(desktop, window, operation)
        before = sample(*points[0])
        previous = window_state(before, window)["title"]
        expected = "SkyTarget " + change
        stack = covered_stack(before, points, cover, sibling, window)
        result, after, during = measure(
            label,
            points,
            before,
            partial(
                desktop.call,
                "desktop_pointer",
                operation=operation,
                **appshot_action_fences(shot),
                **args,
            ),
        )
        assert "Effect unverified" in result["message"]
        codes = {entry["code"] for entry in result["diagnostics"]}
        assert "ProcessTargetedInput" in codes and not codes & {
            "ProcessTargetedInputUnavailable",
            "WindowOrderChanged",
        }, result
        verify_covered(during, stack, before["pointer"], cover, len(points))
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
    control(shown, "menu_item", "Inspect token")
    bring_forward("Cover", cover, "full")


def covered_gestures(
    report: Results, desktop: Desktop, engine: str, window: int, sibling: int, cover: int
) -> None:
    document_gestures(report, desktop, engine, window, sibling, cover)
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
        shot, (point, end), args = track_input(desktop, window, "drag", drag_start=offset)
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
                **args,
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
    # An earlier run on this guest can leave the pointer at the destination.
    subprocess.run([BUILD / "Fixture", "park"], check=True, timeout=5)
    wait_for(lambda: sample()["pointer"] == [10, 10], "pointer parked before hover", 3)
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
