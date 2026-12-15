"""Compare strict refusals with verified inactive window and AX controls."""

import time
import traceback

from macos_qa.delivery import Desktop, Payload, control, engine_app, window_state
from macos_qa.gestures import covered_stack
from macos_qa.packaging import Cell
from macos_qa.probes import BUILD, EVIDENCE, Results, bring_forward, fixture, sample
from macos_qa.strict_sessions import REFUSAL, Session


def run_pages(desktop: Desktop, cell: Cell, report: Results) -> None:
    for engine, app in (("chromium", "Chromium.tar"), ("electron", "Electron.zip")):
        if not (BUILD / app).is_file():
            raise RuntimeError(f"Missing staged {engine}")

        def ready(titles: set[str]) -> bool:
            return all(
                any(title.startswith(f"Sky{label} 0,0,0,0,0,0,0,0,0,0,0,") for title in titles)
                for label in ("Target", "Sibling")
            )

        with engine_app(engine, "strict_page.html", ready) as pid:
            owner = desktop.window(pid, "SkyTarget")
            sibling = desktop.window(pid, "SkySibling")
            required = {"Page check", "Increment fixture", "Inner check", "Gesture track"}
            warm = desktop.observe(owner)
            if not required <= {node.get("name") for node in warm["elements"]}:
                time.sleep(2.4)
                warm = desktop.observe(owner)
                assert required <= {node.get("name") for node in warm["elements"]}
            desktop.call("session_presence", operation="release")
            time.sleep(5)
            with fixture("Shield", str(pid), binary="Background") as shield:
                bring_forward("Shield", shield)
                time.sleep(1)
                session = Session(
                    desktop,
                    cell,
                    owner,
                    sibling,
                    desktop.window(shield, "Shield"),
                    pid,
                    shield,
                    verify_web_events=True,
                    strip_command="page-strip",
                )
                cases = (
                    "exposure",
                    "chrome",
                    "click",
                    "secondary_click",
                    "drag",
                    "cross",
                    "embedded",
                    "stale",
                    "check",
                    "default",
                    "default-drag",
                    "default-secondary",
                )
                trials = [(c, case) for c in ("mcp", "js") for case in cases]
                trials.extend([("mcp", "ordinary"), ("mcp", "foreground")])
                previous = sample()
                assert counts(previous, owner)[:11] == [0] * 11
                for caller, case in trials:
                    label = f"{engine}-{caller}-page-{case}"
                    # Stop before further input if any expected route or effect was lost.
                    try:
                        previous = page_case(session, caller, case, label, previous)
                    except Exception:
                        (EVIDENCE / f"{label}.error").write_text(traceback.format_exc())
                        report.record(label, "FAIL")
                        raise
                    report.record(label, "PASS")


def page_case(session: Session, caller: str, case: str, label: str, previous: Payload) -> Payload:
    reference = case in ("ordinary", "foreground")
    strict = not reference and not case.startswith("default")
    if case == "foreground":
        session.desktop.call("activate_window", window_id=str(session.target))
    else:
        bring_forward("Shield", session.shield)
    time.sleep(0.5)
    shot = session.observe(caller, label)
    method = "click"
    expected = "SnapshotStale" if case == "stale" else REFUSAL if strict else None
    reason = "verify a covered click"
    end_point = None
    if case not in ("check", "exposure", "stale", "default", "ordinary", "foreground"):
        if case == "chrome":
            point, fields = session.point(
                caller, shot, shot, offset=(0.5, 12 / shot["bounds"]["height"])
            )
        elif case == "embedded":
            point, fields = session.point(caller, shot, control(shot, "checkbox", "Inner check"))
        elif case == "click":
            button = control(shot, "button", "Increment fixture")
            point, fields = session.point(caller, shot, button)
        else:
            track = control(shot, "group", "Gesture track")
            if case in ("secondary_click", "default-secondary"):
                reason = "covered menu"
                point, fields = session.point(caller, shot, track, offset=(0.25, 0.5))
                method = "perform_secondary_action"
            else:
                reason = "drop"
                point, start = session.point(caller, shot, track, offset=(0.125, 0.5))
                end_point, end = (
                    session.point(caller, shot, control(shot, "checkbox", "Inner check"))
                    if case == "cross"
                    else session.point(caller, shot, track, offset=(0.875, 0.5))
                )
                assert sample(*end_point)["hit"] == session.shield
                fields = {
                    "from_x": start["x"],
                    "from_y": start["y"],
                    "to_x": end["x"],
                    "to_y": end["y"],
                }
                method = "drag"
        mcp = {
            "operation": "secondary_click" if method == "perform_secondary_action" else method,
            **fields,
        }
        if caller == "mcp" and case == "embedded":
            mcp = {
                "operation": "click",
                "element_index": control(shot, "checkbox", "Inner check")["element_index"],
            }
    else:
        box = control(shot, "checkbox", "Page check")
        point, fields = session.point(caller, shot, box)
        mcp = {"operation": "click", **fields}
        if caller == "mcp" and case != "default":
            mcp = {
                "operation": "activate" if reference else "click",
                "element_index": box["element_index"],
            }
        if case == "stale":
            session.desktop.observe(session.sibling)
    if case.startswith("default") or case in ("check", "ordinary"):
        points = [point] if end_point is None else [point, end_point]
        covered_stack(sample(*point), points, session.shield, session.sibling, session.target)
    record = (
        session.measure(label, lambda: {}, strict=True, point=point)
        if case == "exposure"
        else session.action(
            caller,
            label,
            shot,
            "desktop_action" if reference else "desktop_pointer",
            method,
            strict=strict,
            mcp=mcp,
            js=fields,
            point=point,
            expected=expected,
            require_cover=case != "foreground",
        )
    )
    before, after, published = (record[k] for k in ("before", "after", "published"))
    target, sibling = session.target, session.sibling
    old, new = counts(before, target), counts(published, target)
    prior = counts(previous, target)
    assert counts(published, sibling)[:11] == [0] * 11
    assert window_state(before, sibling) == window_state(published, sibling)
    if case == "foreground":
        # Actual activation can change focus and window transitions.
        assert prior[:3] + prior[5:11] == old[:3] + old[5:11]
    else:
        assert window_state(previous, target) == window_state(before, target)
        assert window_state(previous, sibling) == window_state(before, sibling)
    for state in (after, published):
        expected_state = dict(window_state(before, target))
        if not strict:
            expected_state["title"] = window_state(state, target)["title"]
        assert window_state(state, target) == expected_state
    if strict:
        if expected == REFUSAL and case != "exposure":
            assert reason in record["result"]["message"]
        return published

    result = record["result"]
    if reference:
        assert "through macOS Accessibility" in result["message"]
        if case == "foreground":
            assert record["before"]["front"] == session.pid
    else:
        codes = {entry["code"] for entry in result["diagnostics"]}
        assert any(
            d["code"] == "ProcessTargetedInput" and f"window {target} " in d["message"]
            for d in result["diagnostics"]
        )
        assert not codes & {"ProcessTargetedInputUnavailable", "WindowOrderChanged"}

    # AXPress may invoke a click without mouse events. Window delivery requires
    # one real pair in the renderer. Neither can leave held input or touch the frame.
    pair = new[5] - old[5]
    assert pair == new[6] - old[6] and pair in ((0, 1) if reference else (1,))
    assert new[9:11] == old[9:11] == [0, 0]
    drag, menu = case == "default-drag", case == "default-secondary"
    click = not (drag or menu)
    assert new[:3] == [old[0] + click, old[1] + click, old[2] ^ int(click)]
    assert new[7:9] == [old[7] + drag, old[8] + menu]
    return published


def counts(state: Payload, window: int) -> list[int]:
    name, values = window_state(state, window)["title"].split()
    assert name in ("SkyTarget", "SkySibling")
    result = list(map(int, values.split(",")))
    assert len(result) == 12
    return result
