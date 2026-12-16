"""Covered local Chromium and Electron row reveal, using only installed clients."""

import re
import time
from functools import partial

from macos_qa.delivery import Desktop, Payload, engine_app, window_state
from macos_qa.packaging import Cell
from macos_qa.probes import BUILD, CONTROL, Results, bring_forward, fixture, sample
from macos_qa.scroll import element, positions
from macos_qa.strict_sessions import REFUSAL, Session


def event(title: str) -> tuple[int, float]:
    match = re.search(r"\((\d+) @ (\d+)\)", title)
    return (int(match[1]), int(match[2]) / 1000) if match else (0, 0.0)


def check_cover(
    session: Session, shot: Payload, point: tuple[float, float], *, partial_window: bool
) -> None:
    scene = sample(*point)
    assert scene["hit"] == scene["front"] == session.shield
    cover = window_state(scene, session.cover)["bounds"]
    target = window_state(scene, session.target)["bounds"]
    assert cover["X"] <= target["X"] and cover["Y"] <= target["Y"]
    assert target["Y"] + target["Height"] <= cover["Y"] + cover["Height"]
    right = cover["X"] + cover["Width"]
    assert (target["X"] + target["Width"] > right) == partial_window
    if partial_window:
        rows = [
            node
            for node in shot["elements"]
            if node.get("name") == "Inner list"
            or (node.get("name") or "").startswith(("Inner row ", "Page row "))
        ]
        assert len(rows) == 1 + 120 + 200
        assert all(node["bounds"]["space"] == "stream_pixels" for node in rows)
        last = max(rows, key=lambda n: n["bounds"]["x"] + n["bounds"]["width"])
        edge, _ = session.point("mcp", shot, last, offset=(1, 0.5))
        assert edge[0] <= right


def check_reference(session: Session, record: Payload, moved: str, stationary: str) -> None:
    assert [d["code"] for d in record["result"]["diagnostics"]] == ["AccessibilityScroll"]
    before, after, published = (record[k] for k in ("before", "after", "published"))
    assert before["hit"] == before["front"] == after["hit"] == after["front"] == session.shield
    assert not record["events"]
    for window in (session.sibling, session.cover):
        assert window_state(before, window) == window_state(after, window)
    old = window_state(before, session.target)["title"]
    new = window_state(published, session.target)["title"]
    assert positions(new)[stationary] == positions(old)[stationary]
    assert positions(new)[moved] > positions(old)[moved]
    assert event(new)[0] == event(old)[0] + 1


def web_rows(desktop: Desktop, cell: Cell, report: Results) -> None:
    for engine, app in (("chromium", "Chromium.tar"), ("electron", "Electron.zip")):
        if not (BUILD / app).is_file():
            raise RuntimeError(f"Missing staged {engine}")
        with engine_app(engine, "scroll.html") as pid:
            target = desktop.window(pid, "SkyTarget page=0")
            sibling = desktop.window(pid, "SkySibling page=0")
            # Establish the Accessibility tree while the page is visible.
            warm = desktop.observe(target)
            if not any(n.get("name") == "Inner list" for n in warm["elements"]):
                time.sleep(2.4)
                element(desktop.observe(target), "Inner list")
            # Keep first-capture system UI outside the measured cover interval.
            desktop.call("session_presence", operation="release")
            time.sleep(5)
            with fixture("Shield", str(pid), binary="Background") as shield:
                bring_forward("Shield", shield)
                time.sleep(1)
                session = Session(
                    desktop,
                    cell,
                    target,
                    sibling,
                    desktop.window(shield, "Shield"),
                    pid,
                    shield,
                    verify_web_events=True,
                )
                for case in (
                    "top",
                    "exposure",
                    "columns",
                    "intermediate",
                    "partial",
                    "stacked",
                    "nested",
                ):
                    for caller in ("mcp", "js"):
                        report.check(
                            engine + "-" + caller + "-" + case,
                            partial(rows, report, session, engine, caller, case),
                        )
                for caller in ("mcp", "js"):
                    for case in ("foreground", "ordinary", "down", "up", "stale", "cancel"):
                        bring_forward("Shield", shield)
                        report.check(
                            engine + "-" + caller + "-" + case,
                            partial(rows, report, session, engine, caller, case),
                        )
                if engine == "electron":
                    session.shield_command("strip")
                shot = desktop.observe(target)
                node = element(shot, "Page row 001")
                point, _ = session.point("mcp", shot, node)
                check_cover(session, shot, point, partial_window=engine == "electron")
                setup = session.action(
                    "mcp",
                    engine + "-rows-clip",
                    shot,
                    "desktop_scroll",
                    "scroll",
                    strict=False,
                    point=point,
                    mcp={"element_index": node["element_index"], "direction": "down", "pages": 3},
                    js={},
                )
                check_reference(session, setup, "page", "inner")
                for caller in ("mcp", "js"):
                    report.check(
                        engine + "-" + caller + "-clipped",
                        partial(rows, report, session, engine, caller, "clipped"),
                    )
                report.check(
                    engine + "-fallback", partial(rows, report, session, engine, "mcp", "fallback")
                )
    assert not any(v.startswith("FAIL") for v in report.results.values())


def visible(shot: Payload) -> tuple[int, str]:
    region = element(shot, "Inner list")["bounds"]
    rows = [
        n["name"]
        for n in shot["elements"]
        if (n.get("name") or "").startswith("Inner row ")
        and (b := n.get("bounds"))
        and b["height"] > 2
        and 0 < b["y"] - region["y"] < region["height"] - 2
    ]
    assert rows
    return int(rows[0].split()[-1]), rows[len(rows) // 2]


def nested_rows(shot: Payload) -> list[Payload]:
    region = element(shot, "Nested rows")["bounds"]
    outer = element(shot, "Outer row 001")["bounds"]
    assert outer["height"] == 1 and outer["y"] + 1 == region["y"] + region["height"]
    children = [element(shot, f"Child row {i:03d}")["bounds"] for i in range(1, 9)]
    assert all(row["width"] > 1.5 and row["x"] == outer["x"] for row in children)
    assert sum(row["height"] > 1.5 for row in children) >= 2
    return [region, outer, *children]


def rows(report: Results, session: Session, engine: str, caller: str, case: str) -> None:
    label = f"{engine}-{caller}-rows-{case}"
    reference = case == "ordinary" and caller == "mcp"
    partial_window = reference and engine == "electron"
    if case == "foreground":
        session.desktop.call("activate_window", window_id=str(session.target))
        time.sleep(0.5)
    elif case == "ordinary":
        # Electron can defer ordinary AX reveals until part of its window is visible.
        # Only the ordinary MCP reference and page setup use this narrower cover.
        if partial_window:
            session.shield_command("strip")
        time.sleep(0.5)
    before_shot = session.desktop.observe(session.target)
    nested = nested_rows(before_shot) if case == "nested" else None
    shot = session.observe(caller, label) if caller == "js" else before_shot
    refused = {
        "columns": "Two columns",
        "intermediate": "Clipped list",
        "partial": "Partial row",
        "stacked": "Stacked lists",
        "nested": "Nested rows",
    }
    node = element(shot, refused.get(case, "Inner list"))
    offset = (0.65 if case == "columns" else 0.18, {"stacked": 0.25, "nested": 0.75}.get(case, 0.5))
    point, pixels = session.point(caller, shot, node, offset=offset)
    if case != "foreground":
        check_cover(session, before_shot, point, partial_window=partial_window)
    direction = "up" if case in ("top", "up", "partial") else "down"
    expected = None
    if case == "stale":
        session.desktop.observe(session.sibling)
        expected = "SnapshotStale"
    elif case == "clipped" or case in refused:
        expected = REFUSAL
    elif case == "cancel":
        marker = CONTROL / "watching"
        marker.unlink(missing_ok=True)
        session.shield_command(visible(before_shot)[1])
        assert marker.is_file(), "could not retain witness row"
        expected = (
            "CuaActionOutcomeUnknown" if caller == "mcp" else "SKY_CUA_ACTION_OUTCOME_UNKNOWN"
        )
    strict = case not in ("ordinary", "foreground", "fallback")
    record = (
        session.measure(label, lambda: {}, strict=True, point=point)
        if case == "exposure"
        else session.action(
            caller,
            label,
            shot,
            "desktop_scroll",
            "scroll",
            strict=strict,
            mcp={"element_index": node["element_index"], "direction": direction},
            js={**pixels, "direction": direction},
            point=point,
            expected=expected,
            interrupt=CONTROL / "page-changed" if case == "cancel" else None,
        )
    )
    if reference:
        check_reference(session, record, "inner", "page")
    if case in refused:
        reason = {
            "columns": "single column",
            "intermediate": "enclosing web region",
            "partial": "confirm the edge",
            "stacked": "nested list",
            "nested": "nested list",
        }[case]
        assert reason in record["result"]["message"]
    if case == "foreground":
        assert record["before"]["front"] == record["before"]["hit"] == session.pid
    else:
        assert record["before"]["front"] == record["before"]["hit"] == session.shield
    before = window_state(record["before"], session.target)["title"]
    after = window_state(record["published"], session.target)["title"]
    if nested is not None:
        # A covered renderer can delay the title change. Check the actual
        # child frames as well as the outer row and the published counters.
        assert nested == nested_rows(record["readback"])
        assert " child=" not in after and " outer=" not in after
    if strict and case != "clipped":
        old, _ = visible(before_shot)
        current, _ = visible(record["readback"])
        if case in ("top", "stale", "exposure") or case in refused:
            assert old == current
        else:
            assert current != old and (current > old) == (direction == "down")
    if case in ("top", "clipped", "stale", "exposure") or case in refused:
        assert before == after
        if case == "top":
            assert (
                positions(after)["inner"] == 0
                and "Nothing was scrolled" in record["result"]["message"]
            )
        report.record(label, "NO CALLBACK")
        return
    if case == "fallback":
        assert record["after"]["front"] == session.pid
        assert record["result"]["diagnostics"][0]["code"] == "BackgroundScrollUnavailable"
    check_motion(before, after, record, direction, strict)
    report.record(label, "ONE INNER LIST CALLBACK" if strict else "INNER LIST ONLY")


def check_motion(before: str, after: str, record: Payload, direction: str, strict: bool) -> None:
    previous, current = positions(before), positions(after)
    assert previous["page"] == current["page"]
    assert current["inner"] != previous["inner"]
    assert (current["inner"] > previous["inner"]) == (direction == "down")
    if strict:
        count, timestamp = event(after)
        assert count == event(before)[0] + 1
        assert record["start"] - 0.002 <= timestamp <= record["ticks"][-1]["time"] - 2
        if record["result"].get("success"):
            message = record["result"]["message"]
            claim = re.search(r"by (at least )?([\d.]+) points", message)
            assert claim, message
            actual = abs(current["inner"] - previous["inner"])
            distance = float(claim[2])
            assert 0 < distance <= actual if claim[1] else abs(distance - actual) <= 0.5
