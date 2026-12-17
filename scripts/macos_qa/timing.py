"""One-factor native gaps, a receiver ledger and independent settlement checks."""

import hashlib
import json
import math
import re
import subprocess
import time
from collections import Counter
from collections.abc import Callable
from functools import partial
from itertools import pairwise
from typing import Any

from effect_trace import Trace, now
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.cua import desktop_typing
from macos_qa.delivery import (
    REQUESTS,
    Desktop,
    control,
    daemon,
    engine_app,
    save,
    verify_trace,
    window_state,
)
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    Results,
    bring_forward,
    fixture,
    probe,
    probe_digests,
    sample,
    wait_for,
)
from macos_qa.shortcuts import configure, exercise

Row = dict[str, Any]
EXPECTED = {
    "click": ["d1", "u1", "effect"],
    "hover": ["d1", "u1", "effect"],
    "double": ["d1", "u1", "d2", "u2", "effect"],
    "drag": ["d1", "move", "u1", "effect"],
    "abort_drag": ["d1", "u1"],
    "scroll": ["wheel"] * 3 + ["effect"],
    "chord": ["shift", "key", "effect", "up", "release"],
    "abort_chord": ["shift", "release"],
    "text": ["key", "up", "key", "effect", "up"],
    "press": ["press", "effect"],
}
WEB = {
    "click": ["d1", "u1", "c1", "effect"],
    "double": ["d1", "u1", "c1", "effect", "d2", "u2", "c2", "effect", "b2"],
}


def score(trial: Row, events: list[Row], redirected: int) -> Row:
    op = trial["op"]
    expected = (WEB if trial["web"] else EXPECTED)[op]
    kinds = [event["kind"] for event in events if event["kind"] != "hover"]
    if op == "drag":
        kinds = [k for i, k in enumerate(kinds) if k != "move" or kinds[i - 1] != "move"]
    missing = (Counter(expected) - Counter(kinds)).total()
    extra = (Counter(kinds) - Counter(expected)).total()
    effects = [event["ns"] for event in events if event["kind"] == "effect"]
    accepted = (effects[-1] - trial["dispatch"]) / 1e6 if effects else None
    gap = trial["gap"]
    posts = trial["posts"]
    # CGEventType 13 is an activation notice. A primed AppKit pair targets
    # a point outside the content. Retain the posts but time the real pair.
    if trial["route"] == "window":
        posts = [p for p in posts if p[0] in (1, 2)][-2 * (2 if op == "double" else 1) :]
    spacing = [(b[1] - a[1]) / 1e6 for a, b in pairwise(posts)]
    indices = {
        "hover": [0],
        "hold": [0 if trial["route"] == "window" else 1],
        "between": [1 if trial["route"] == "window" else 2],
        "wheel": [1, 2],
        "edge": [1, -1],
        "step": list(range(2, len(spacing) - 1)),
        "text": [1],
        "chord": list(range(len(spacing))),
        "none": [],
    }
    gaps = [spacing[i] for i in indices[gap] if -len(spacing) <= i < len(spacing)]
    ok = (
        kinds == expected
        and not redirected
        and not trial["held"]
        and (accepted is None or accepted >= 0)
        and (gap == "none" or bool(gaps))
    )
    return {
        **trial,
        "events": events,
        "spacing": gaps,
        "accept": accepted,
        "missing": missing,
        "extra": extra,
        "redirected": redirected,
        "ok": ok,
    }


def summary(rows: list[Row]) -> list[Row]:
    def pct(data: list[float], f: float) -> float | None:
        return round(sorted(data)[math.ceil(len(data) * f) - 1], 3) if data else None

    groups: dict[str, list[Row]] = {}
    for row in rows:
        key = "/".join(str(row[k]) for k in ("engine", "layout", "route", "op", "gap", "ms"))
        groups.setdefault(key, []).append(row)
    result = []
    for key, group in groups.items():
        times = [r["accept"] for r in group if r["ok"] and r["accept"] is not None]
        spacing = [gap for r in group for gap in r["spacing"]]
        result.append(
            {
                "case": key,
                "n": len(group),
                "passed": sum(r["ok"] for r in group),
                **{k: sum(r[k] for r in group) for k in ("missing", "extra", "redirected", "held")},
                "gap50": pct(spacing, 0.5),
                "p50": pct(times, 0.5),
                "p95": pct(times, 0.95),
            }
        )
    return result


def mode(command: str) -> None:
    marker = CONTROL / "Timing"
    tmp = marker.with_suffix(".tmp")
    tmp.write_text(command)
    tmp.replace(marker)
    wait_for(lambda: not marker.exists(), "AppKit fixture configuration")


def helper(*args: object) -> str:
    return subprocess.check_output([BUILD / "Timing", *map(str, args)], timeout=5, text=True)


def ledger() -> list[Row]:
    return [
        json.loads(line)
        for line in (EVIDENCE / "Timing.log").read_text().splitlines()
        if line.startswith("{")
    ]


def offset() -> int:
    left = now()
    wall = time.time_ns()
    right = now()
    assert right - left < 1_000_000
    return (left + right) // 2 - wall


def web_receipt(title: str, correction: int) -> tuple[int, list[Row]]:
    found = re.search(r"SkyTarget ledger (\d+) ([0-9a-z]+)", title)
    assert found, "missing window receipt"
    origin = int(found[2], 36)
    events = [
        {"kind": k, "ns": (origin + int(delta, 36)) * 1000 + correction}
        for k, delta in re.findall(r"([a-z0-9]+)Z([a-z0-9]+)", title)
    ]
    return int(found[1]), events


def web_ledger(d: Desktop, win: int, state: Row) -> str:
    # Hidden Chromium pages can defer AX updates. Only after saving the
    # covered result and verifying the entire interval, reveal the fixture
    # for readback. Never repeat the click to get a new receipt.
    target = window_state(state, win)
    pid, front = target["pid"], state["front"]
    count, _ = web_receipt(target["title"], 0)
    prefix = f"Receipt {count} "
    try:
        if front != pid:
            helper("front", pid)
            wait_for(lambda: sample()["front"] == pid, "fixture visible for readback")
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            for element in d.observe(win)["elements"]:
                name = element.get("name") or ""
                if element["role"] == "button" and name.startswith(prefix):
                    return name
            time.sleep(0.1)
        raise AssertionError("AX ledger did not reach the window counter")
    finally:
        if front != pid:
            bring_forward("Cover", front, "full")


def batch(
    rows: list[Row],
    engine: str,
    pid: int,
    win: int,
    front: int,
    at: tuple[float, float],
    route: str,
    op: str,
    gap: str,
    reduced: int,
    sibling: int | None = None,
    layout: str = "US",
    *,
    desktop: Desktop | None = None,
) -> None:
    web = engine != "appkit"
    if not web:
        mode(op)
    settings = [None, reduced, 0, 0, None, reduced, reduced, 0, None] if reduced else [None] * 3
    candidate = web and op == "click" and route == "window"
    if candidate:
        # Keep the prior 30 ms hold in the matrix. None now exercises
        # the production 12 ms hold, without a test override.
        settings = [30 if ms is None else None if ms == reduced else ms for ms in settings] * 2
    inputs = {
        "engine": engine,
        "layout": layout,
        "pid": pid,
        "id": win,
        "front": front,
        "x": at[0],
        "y": at[1],
        "web": web,
        "route": route,
        "op": op,
        "gap": gap,
        "settings": settings,
    }
    label = f"{engine}-{layout}-{route}-{op}-{gap}"
    # The cover can become the front app before its window is above the target.
    wait_for(lambda: sample(*at)["hit"] == front, f"{label} front window", 3)
    before = sample(*at)
    save(label + "-before", before)
    assert before["front"] == front and before["buttons"] == before["modifiers"] == 0
    assert before["hit"] == front
    cover = EVIDENCE / "Cover.log"
    cursor = cover.stat().st_size
    began = time.time()
    start = offset()
    if op == "press":
        trials = [json.loads(helper("press", pid, *at)) for _ in settings]
    else:
        try:
            raw = probe("native_timing", NATIVE_TRIAL=json.dumps(inputs))
        finally:
            (EVIDENCE / "live_native_timing.log").rename(EVIDENCE / (label + ".log"))
        trials = [
            json.loads(line.split("trial ", 1)[1]) for line in raw.splitlines() if "trial {" in line
        ]
    returned = time.time()
    assert len(trials) == len(settings)
    time.sleep(0.25)
    end = offset()
    after = sample(*at)
    save(label + "-after", after)
    assert after["front"] == front
    assert after["buttons"] == after["modifiers"] == 0
    if route != "hid":
        assert before["pointer"] == after["pointer"]
    lines = cover.read_bytes()[cursor:].decode().splitlines()
    redirects = sum('"key"' in line or '"down"' in line for line in lines)
    if web:
        assert desktop and sibling and window_state(before, sibling) == window_state(after, sibling)
        if route == "window":
            assert after["hit"] == front
            check_cover(lines, before, front, pid, began, returned)
        assert abs(end - start) < 1_000_000
        previous, _ = web_receipt(window_state(before, win)["title"], start)
        title = window_state(after, win)["title"]
        count, events = web_receipt(
            title + " " + web_ledger(desktop, win, after), (start + end) // 2
        )
        assert count - previous == sum(
            e["kind"] == "effect" and e["ns"] >= trials[0]["dispatch"] for e in events
        ), "incomplete effect ledger"
    else:
        events = ledger()
    for i, trial in enumerate(trials):
        until = trials[i + 1]["dispatch"] if i + 1 < len(trials) else now()
        seen = [e for e in events if trial["dispatch"] <= e["ns"] < until]
        rows.append(score({**inputs, **trial}, seen, redirects))
    save("native-trials", rows)
    save("native-summary", summary(rows))
    trace = Trace(1)
    for index, row in enumerate(rows[-len(trials) :], len(rows) - len(trials) + 1):
        points = [("dispatch", row["dispatch"]), ("response", row["end"])]
        points.extend(("post", ns) for _, ns in row["posts"])
        points.extend(
            ("effect" if e["kind"] == "effect" else "callback", e["ns"]) for e in row["events"]
        )
        # A deactivation notice can follow mouse-up. A wheel has no release.
        final_up = next((ns for kind, ns in reversed(row["posts"]) if kind in (2, 11, 12)), None)
        if final_up is not None:
            points.append(("release", final_up))
        for event, ns in sorted(points, key=lambda x: x[1]):
            trace.mark(event, ns, step=index)
    trace.export(EVIDENCE / "native-trace.jsonl")

    group = rows[-len(trials) :]
    print(label, sum(r["ok"] for r in group), len(group), flush=True)
    assert all(r["ok"] for r in group if r["ms"] is None), f"{label} default failed"
    if candidate:
        assert all(r["ok"] for r in group if r["ms"] == 30), f"{label} prior hold failed"


def keyboard(
    d: Desktop,
    win: int,
    *,
    key: str | None = None,
    text: str | None = None,
    expected: str | None = None,
    after_observe: Callable[[], None] | None = None,
) -> None:
    # Desktop.call persists arguments. Record only the outcome for these probes.
    args = (
        {"operation": "press_key", "key": key} if key else {"operation": "type_text", "text": text}
    )
    fences = appshot_action_fences(d.observe(win))
    if after_observe:
        after_observe()
    response = d.client.tools_call(next(REQUESTS), "desktop_keyboard", {**args, **fences})
    result = grouped_structured_result(response)
    error = result["code"] if response.get("isError") else None
    assert error == expected, (error, result.get("message") if error else None)


def expect(first: int, kinds: list[str]) -> None:
    time.sleep(0.2)
    observed = [r["kind"] for r in ledger()[first:] if r["kind"] != "hover"]
    assert observed == kinds, observed


def direct_key(d: Desktop, win: int, key: str) -> None:
    mode("direct-" + key)
    first = len(ledger())
    keyboard(d, win, key="char:" + key)
    expect(first, ["key", "effect", "up"])


def layout_controls(d: Desktop, win: int, source: str) -> None:
    if source == "French":
        mode("position")
        first = len(ledger())
        keyboard(d, win, key="a")
        expect(first, ["key", "effect", "up"])
        first = len(ledger())
        keyboard(d, win, key="cmd+a", expected="ActionUnsupportedForEnvironment")
        keyboard(d, win, key="char:^", expected="ActionUnsupportedForEnvironment")
    else:
        first = len(ledger())
        keyboard(d, win, key="char:é", expected="ActionUnsupportedForEnvironment")
    expect(first, [])


def layouts(d: Desktop, win: int, report: Results) -> None:
    try:
        for i, source in enumerate(("US", "French", "US")):
            helper("select", source)
            time.sleep(0.25)
            for key in ("a", "w"):
                report.check(f"{i}-{source}-direct-{key}", partial(direct_key, d, win, key))
            report.check(f"{i}-{source}-controls", partial(layout_controls, d, win, source))
        mode("literal")
        first = len(ledger())
        keyboard(d, win, text="e\u0301界")
        expect(first, ["key", "effect", "up"])

        mode("switch")
        first = len(ledger())
        keyboard(d, win, text="01234567890123456789界")
        expect(first, ["key", "changed", "up", "key", "effect", "up"])
        direct_key(d, win, "w")
    finally:
        helper("select", "US")


def redirect_inside_window(d: Desktop, win: int) -> None:
    mode("redirect")
    first = len(ledger())
    try:
        keyboard(d, win, text="01234567890123456789界", expected="CuaActionOutcomeUnknown")
    finally:
        time.sleep(0.3)
        mode("checkPeer")
    observed = [r["kind"] for r in ledger()[first:] if r["kind"] not in ("hover", "up")]
    assert observed == ["key", "redirect", "empty"], observed


def guards(d: Desktop, win: int) -> None:
    first = len(ledger())
    mode("secure")
    try:
        keyboard(d, win, key="a", expected="ActionUnsupportedForEnvironment")
    finally:
        mode("unsecure")
    keyboard(d, win, key="cmd+é", expected="ActionUnsupportedForEnvironment")
    expect(first, [])
    mode("hold")
    try:
        wait_for(lambda: sample()["modifiers"] != 0, "synthetic Shift down")
        first = len(ledger())
        keyboard(d, win, key="a", expected="ActionUnsupportedForEnvironment")
        expect(first, [])
        assert sample()["modifiers"] != 0
    finally:
        mode("release")
        wait_for(lambda: sample()["modifiers"] == 0, "fixture released Shift")


def service_chord(d: Desktop, win: int, front: int) -> None:
    mode("chord")
    first = len(ledger())
    keyboard(d, win, key="Shift+Left")
    expect(first, EXPECTED["chord"])
    state = sample()
    assert state["front"] == front and state["modifiers"] == 0


def divert_during_protection_read(d: Desktop, win: int) -> None:
    mode("plainEditor")
    try:
        first = len(ledger())
        keyboard(d, win, key="a", expected="SnapshotStale", after_observe=partial(mode, "divert"))
    finally:
        mode("endEditor")
    expect(first, ["divert", "empty"])


def protected_editor(d: Desktop, win: int, pid: int, cover: int) -> None:
    mode("plainEditor")
    try:
        first = len(ledger())
        keyboard(d, win, text="x")
        expect(first, ["editorKey", "up"])
        mode("protectEditor")
        expect(first, ["editorKey", "up", "protected"])
        first = len(ledger())
        probe("protected_recipient", TIMING_PID=str(pid))
        for front in (pid, cover):
            if front == cover:
                bring_forward("Cover", cover, "full")
            keyboard(d, win, key="a", expected="ActionUnsupportedForEnvironment")
            keyboard(d, win, text="x", expected="ActionUnsupportedForEnvironment")
            assert sample()["front"] == front
    finally:
        mode("endEditor")
        bring_forward("Timing", pid)
    expect(first, ["empty"])


def navigation(d: Desktop, win: int) -> None:
    mode("navigation")
    first = len(ledger())
    for _ in range(2):
        keyboard(d, win, key="Down")
    keyboard(d, win, text="x")
    expect(first, ["key", "up", "key", "up", "key", "effect", "up"])


def unscoped_limit(d: Desktop, win: int, pid: int) -> None:
    mode("seed")
    try:
        shot = d.observe(win)
        point, _ = d.point(shot, control(shot, "text", "Clear field"))
        before = sample(*point)
        assert before["front"] == before["hit"] == pid
        mode("budget")
        first = len(ledger())
        probe("unscoped_typing_limit", TIMING_PID=str(pid), TIMING_FIELD=json.dumps(point))
        expect(first, [])
        mode("checkBudget")
        expect(first, ["untouched"])
        after = sample()
        assert after["front"] == pid and after["pointer"] == before["pointer"]
        save(
            "unscoped-limit",
            {
                "front": [before["front"], after["front"]],
                "hit": before["hit"],
                "pointer": [before["pointer"], after["pointer"]],
                "events": ledger()[first:],
            },
        )
    finally:
        mode("resetPeer")


def clear_field(d: Desktop, win: int, *, french: bool = False, replaced: bool = False) -> None:
    mode("seed")
    try:
        if french:
            helper("select", "French")
            time.sleep(0.25)
        shot = d.observe(win)
        field = control(shot, "text", "Clear field")
        mode("replacePeer" if replaced else "fallback")
        error = "ActionUnsupportedForEnvironment" if french else None
        first = len(ledger())
        result = d.call(
            "desktop_set_value",
            expected_error="SnapshotStale" if replaced else error,
            **appshot_action_fences(shot),
            element_index=field["element_index"],
            value="",
        )
        if french or replaced:
            mode("unchangedPeer")
            expect(first, ["unchanged"])
            return
        assert "CGEvent" in result["message"], result["message"]
        wait_for(lambda: any(r["kind"] == "up" for r in ledger()[first:]), "Backspace release")
        mode("checkPeer")
        events = [r["kind"] for r in ledger()[first:] if r["kind"] not in ("hover", "release")]
        assert events == ["field", "cleared", "up", "empty"], events
    finally:
        mode("resetPeer")
        if french:
            helper("select", "US")


def native(d: Desktop, rows: list[Row], report: Results) -> None:
    with fixture("Cover", "full") as cover, fixture("Timing", binary="Timing") as pid:
        bring_forward("Timing", pid)
        win = d.window(pid, "Timing ")
        shot = d.observe(win)
        button, _ = d.point(shot, control(shot, "button", "Accept"))
        b = window_state(sample(), win)["bounds"]
        at = (b["X"] + 110.0, b["Y"] + 135.0)
        bring_forward("Cover", cover, "full")
        bring_forward("Timing", pid)
        report.check("layouts", partial(layouts, d, win, report))
        report.check("guards", partial(guards, d, win))
        report.check("same-window-redirect", partial(redirect_inside_window, d, win))
        report.check("protected-content", partial(protected_editor, d, win, pid, cover))
        report.check("getter-diversion", partial(divert_during_protection_read, d, win))
        report.check("navigation", partial(navigation, d, win))
        for i in range(3):
            report.check(f"clear-field-{i}", partial(clear_field, d, win))
            report.check(f"replaced-field-{i}", partial(clear_field, d, win, replaced=True))
        report.check("French-clear", partial(clear_field, d, win, french=True))
        report.check("French-replaced", partial(clear_field, d, win, french=True, replaced=True))
        report.check("unscoped-limit", partial(unscoped_limit, d, win, pid))
        report.check("foreground-chord", partial(service_chord, d, win, pid))
        bring_forward("Timing", pid)
        report.check(
            "press", partial(batch, rows, "appkit", pid, win, pid, button, "ax", "press", "none", 0)
        )
        bring_forward("Timing", pid)
        for op, gap, ms in (
            ("click", "hold", 12),
            ("hover", "hover", 12),
            ("double", "between", 15),
            ("drag", "edge", 30),
            ("drag", "step", 4),
            ("scroll", "wheel", 4),
            ("text", "text", 2),
            ("chord", "chord", 2),
            ("abort_drag", "none", 0),
            ("abort_chord", "none", 0),
        ):
            report.check(
                f"hid-{op}-{gap}",
                partial(batch, rows, "appkit", pid, win, pid, at, "hid", op, gap, ms),
            )
        bring_forward("Cover", cover, "full")
        report.check("process-chord", partial(service_chord, d, win, cover))
        bring_forward("Cover", cover, "full")
        for op, gap, ms in (
            ("text", "text", 2),
            ("chord", "chord", 2),
            ("click", "hold", 12),
            ("double", "between", 15),
        ):
            route = "process" if op in ("text", "chord") else "window"
            # A primed AppKit press can raise the window without activating
            # its app. Restore the initial cover for each independent batch.
            if route == "window":
                bring_forward("Cover", cover, "full")
            report.check(
                f"{route}-{op}-{gap}",
                partial(batch, rows, "appkit", pid, win, cover, at, route, op, gap, ms),
            )


def service_click(d: Desktop, win: int, peer: int, cover: int) -> None:
    shot = d.observe(win)
    point, pixels = d.point(shot, control(shot, "button", "Accept timing sample"))
    before = sample(*point)
    assert before["front"] == before["hit"] == cover
    count, _ = web_receipt(window_state(before, win)["title"], 0)
    first_ns = time.time_ns()
    result = d.call(
        "desktop_pointer",
        operation="click",
        **appshot_action_fences(shot),
        x=pixels["x"],
        y=pixels["y"],
    )
    returned = time.time()
    time.sleep(0.45)
    after = sample(*point)
    assert after["front"] == after["hit"] == cover and after["buttons"] == 0
    assert window_state(before, peer) == window_state(after, peer)
    codes = {entry["code"] for entry in result["diagnostics"]}
    assert "ProcessTargetedInput" in codes
    assert codes.isdisjoint({"WindowOrderChanged", "ProcessTargetedInputUnavailable"})
    lines = (EVIDENCE / "Cover.log").read_text().splitlines()
    assert not any('"down"' in line or '"key"' in line for line in lines)
    check_cover(lines, before, cover, window_state(before, win)["pid"], first_ns / 1e9, returned)
    final, events = web_receipt(
        window_state(after, win)["title"] + " " + web_ledger(d, win, after), 0
    )
    received = [e for e in events if e["ns"] >= first_ns]
    save(f"{win}-service-{count}", {"before": before, "after": after, "received": received})
    assert final == count + 1 and [e["kind"] for e in received] == WEB["click"]


def check_cover(
    lines: list[str], before: Row, cover: int, pid: int, first: float, returned: float
) -> None:
    stack = [w["id"] for w in before["windows"] if w["pid"] in (cover, pid) and w["layer"] == 0]
    trace = [json.loads(line) for line in lines if '"order"' in line]
    verify_trace(
        [t for t in trace if t["time"] >= first],
        stack,
        before["pointer"],
        returned=returned,
        settling=returned,
    )


def web_engine(d: Desktop, rows: list[Row], engine: str, report: Results) -> None:
    with (
        engine_app(
            engine,
            "timing.html",
            lambda titles: all(
                any((t or "").startswith(label + " ledger") for t in titles)
                for label in ("SkyTarget", "SkySibling")
            ),
        ) as pid,
        fixture("Cover", "full", str(pid)) as cover,
    ):
        helper("front", pid)
        wait_for(lambda: sample()["front"] == pid, "engine active")
        win = d.window(pid, "SkyTarget")
        peer = d.window(pid, "SkySibling")
        # A window title can update before Chromium publishes the page's AX tree.
        wait_for(
            lambda: any(
                e.get("name") == "Accept timing sample" for e in d.observe(win)["elements"]
            ),
            "web button",
        )
        shot = d.observe(win)
        at, _ = d.point(shot, control(shot, "button", "Accept timing sample"))
        # A first observation can lose foreground during fixture startup.
        # Establish a fresh, verified reference before any measured input.
        bring_forward("Cover", cover, "full")
        helper("front", pid)
        wait_for(lambda: sample(*at).get("hit") == pid and sample()["front"] == pid, "web target")
        for route, front in (("hid", pid), ("window", cover)):
            if route == "window":
                bring_forward("Cover", cover, "full")
                report.check(f"{engine}-service-click", partial(service_click, d, win, peer, cover))
            for op, gap, ms in (("click", "hold", 12), ("double", "between", 15)):
                report.check(
                    f"{engine}-{route}-{op}",
                    partial(
                        batch,
                        rows,
                        engine,
                        pid,
                        win,
                        front,
                        at,
                        route,
                        op,
                        gap,
                        ms,
                        peer,
                        desktop=d,
                    ),
                )
        try:
            helper("select", "French")
            time.sleep(0.25)
            report.check(
                f"{engine}-French-service-click", partial(service_click, d, win, peer, cover)
            )
            report.check(
                f"{engine}-French",
                partial(
                    batch,
                    rows,
                    engine,
                    pid,
                    win,
                    cover,
                    at,
                    "window",
                    "click",
                    "hold",
                    12,
                    peer,
                    "French",
                    desktop=d,
                ),
            )
        finally:
            helper("select", "US")

        report.check(f"{engine}-nested", partial(nested_editor, d, win, pid))


def nested_editor(d: Desktop, win: int, pid: int) -> None:
    helper("front", pid)
    wait_for(lambda: sample()["front"] == pid, "editor active")
    shot = d.observe(win)
    field = control(shot, "text", "Nested editor")
    at, pixels = d.point(shot, field)
    assert sample(*at)["hit"] == pid
    d.call(
        "desktop_pointer",
        operation="click",
        **appshot_action_fences(shot),
        x=pixels["x"],
        y=pixels["y"],
    )
    keyboard(d, win, text="01234567890123456789x")
    wait_for(
        lambda: "nested accepted" in window_state(sample(), win)["title"],
        "nested field received both segments",
    )
    start = now()
    keyboard(d, win, text="0123456789" * 200)
    elapsed = now() - start
    wait_for(lambda: "nested long" in window_state(sample(), win)["title"], "100 more segments")
    save(f"{pid}-nested", {"segments": 100, "observe_and_type_ns": elapsed})


def shortcuts(d: Desktop) -> None:
    with fixture("Shortcuts") as pid, fixture("Cover", "full", str(pid)) as cover:
        win = d.window(pid, "Editor ")
        peer = d.window(pid, "Peer ")
        for name, label, title in (
            ("cmd+a", "select", "Editor 1 0:9"),
            ("ctrl+a", "caret", "Editor 2 0:0"),
        ):
            configure("reset")
            exercise(d, pid, cover, win, peer, name, label, title)
        for case in ("disable", "duplicate"):
            configure("reset")
            configure(case)
            exercise(
                d, pid, cover, win, peer, "cmd+a", case, error="ActionUnsupportedForEnvironment"
            )


def run_timing() -> None:
    rows: list[Row] = []
    save(
        "native-build",
        {
            "tests": probe_digests(),
            **{
                name: hashlib.sha256((BUILD / name).read_bytes()).hexdigest()
                for name in ("sky-cua-service", "Timing")
            },
        },
    )
    helper("select", "US")
    with daemon(model_width=960) as d:
        report = Results()
        for engine in ("chromium", "electron"):
            report.check(engine, partial(web_engine, d, rows, engine, report))
        report.check("native", partial(native, d, rows, report))
        report.check("redirect", partial(desktop_typing, d))
        report.check("shortcuts", partial(shortcuts, d))
        assert all(status == "PASS" for status in report.results.values()), report.results
    assert any(not r["ok"] for r in rows if r["op"] == "hover" and r["ms"] == 0)
