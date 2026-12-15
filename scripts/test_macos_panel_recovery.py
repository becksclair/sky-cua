"""The panel recovery check's verdicts and places, without a display."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from macos_qa import panel_guest
from macos_qa.panel_guest import select
from macos_qa.panel_recovery import (
    RECOVERY_S,
    Expect,
    Unavailable,
    judge,
    longest_misplacement,
    misplaced,
    new_private,
    overall,
    parse,
    smaller_side,
    straddling,
    transitions,
    visible,
    within,
)

MAIN = {"id": 1, "bounds": [0.0, 0.0, 1728.0, 1117.0], "scale": 2.0, "main": True}
SECOND = {"id": 2, "bounds": [-2560.0, 0.0, 2560.0, 1440.0], "scale": 1.0, "main": False}
TARGET = [-2260.0, 200.0, 560.0, 380.0]

Row = dict[str, Any]


def tick(time: float = 0, order: str = "panel target other", **more: Any) -> Row:
    """The target on the second display, with an ordinary window on the main one."""
    displays = more.pop("displays", [MAIN, SECOND])
    return {
        "time": time,
        "displays": displays,
        "orders": {"1": ["panel", "other"], "2": order.split()},
        "order": order.split(),
        "panels": [{"window": d["id"], "bounds": d["bounds"]} for d in displays],
        "frames": {"target": TARGET},
        "front": "other",
        "front_changes": 0,
        "others_reordered": 0,
        "same_display_reorders": 0,
        "hidden_titlebars": 0,
        "pointer_moved": False,
        "input_idle": 1000.0,
        **more,
    }


def ticks(*orders: str, **more: Any) -> list[Row]:
    return [tick(i * 0.05, order, **more) for i, order in enumerate(orders)]


def case(rows: list[Row], calls: list[float] | None = None, covers: tuple[str, ...] = ()) -> Row:
    """Judged from 0.25 s on."""
    return judge(rows, calls or [0.0], Expect("target", covers), 0, 0.25, rows[-1]["time"])


GOOD = "panel target other"
RENDERING = {
    "active_output_count": 2,
    "rendered_output_count": 2,
    "coverage": "full",
    "visible_overlay": True,
}


def test_a_settled_panel_passes_and_reports_how_long_it_took() -> None:
    row = case(ticks("target panel", "target panel", *[GOOD] * 18))
    assert row["verdict"] == "pass" and row["settled_ms"] == 50
    assert row["orders"]["2"] == ["panel", "target", "other"]


@pytest.mark.parametrize("first_changed", [5, 24])
def test_detach_keeps_initial_migration_distinct_from_settled_reorders(first_changed: int) -> None:
    rows = ticks(*[GOOD] * 25)
    for row in rows[1:]:
        row.update(others_reordered=1, same_display_reorders=1)
    assert case(rows)["verdict"] == "fail"

    def detach() -> Row:
        return judge(
            rows, [], Expect("target"), 0, 0.25, rows[-1]["time"], recovery_capabilities=RENDERING
        )

    result = detach()
    assert result["verdict"] == "pass" and result["same_display_reorders"] == 1
    assert result["settled_reorders"] == 0
    for row in rows[first_changed:]:
        row.update(others_reordered=2, same_display_reorders=2)
    result = detach()
    assert result["verdict"] == "fail" and result["settled_reorders"] == 1


@pytest.mark.parametrize("baseline", [[], [tick(0)]])
def test_detach_needs_a_recent_baseline_before_the_hold(baseline: list[Row]) -> None:
    rows = baseline + ticks(*[GOOD] * 30)[10:]
    result = judge(
        rows, [], Expect("target"), 0, 0.5, rows[-1]["time"], recovery_capabilities=RENDERING
    )
    assert result["verdict"] == "inconclusive"


@pytest.mark.parametrize(
    "change",
    [
        {"rendered_output_count": 1},
        {"active_output_count": 1, "rendered_output_count": 1},
        {"coverage": "none"},
        {"visible_overlay": False},
    ],
)
def test_correct_order_cannot_hide_missing_surfaces_after_reconnect(change: Row) -> None:
    rows = ticks(*[GOOD] * 25)
    row = judge(
        rows,
        [],
        Expect("target"),
        0,
        0.25,
        rows[-1]["time"],
        recovery_capabilities=RENDERING | change,
    )
    assert row["verdict"] == "fail"
    assert row["problems"] == ["the renderer has not recovered on all 2 displays"]


def test_order_on_a_shared_display_is_distinct_from_global_enumeration() -> None:
    rows = ticks(*[GOOD] * 20)
    rows[-1].update(others_reordered=2, hidden_titlebars=1)
    row = case(rows)
    assert row["unrelated_reorders"] == 2 and row["same_display_reorders"] == 0
    assert row["hidden_titlebar_samples"] == 1 and row["verdict"] == "pass"
    rows[-1]["same_display_reorders"] = 1
    assert case(rows)["verdict"] == "fail"


@pytest.mark.parametrize(
    ("order", "problem"),
    [
        ("target panel", "nothing is directly above target"),
        ("panel other target", "other is directly above target"),
        ("panel other", "target is not on its display"),
    ],
)
def test_a_wrong_order_fails(order: str, problem: str) -> None:
    row = case(ticks(*[order] * 20))
    assert row["verdict"] == "fail" and row["problems"] == [problem]


def test_the_cover_must_stay_above_the_panel() -> None:
    assert case(ticks(*["cover panel target"] * 20), covers=("cover",))["verdict"] == "pass"
    for order in ("panel target cover", "panel target"):
        assert case(ticks(*[order] * 20), covers=("cover",))["verdict"] == "fail"


def test_a_target_across_an_edge_is_read_on_the_display_with_most_of_it() -> None:
    across = tick(order="cover panel target", frames={"target": [-340.0, 200.0, 560.0, 380.0]})
    across["orders"]["1"] = ["target", "cover", "panel"]
    assert misplaced(across, Expect("target", ("cover",))) == []
    across["orders"] = {"1": ["cover", "panel", "target"], "2": ["target", "panel"]}
    assert "nothing is directly above target" in misplaced(across, Expect("target"))


def test_the_target_must_be_where_it_was_put_and_over_what_it_was_raised_above() -> None:
    assert misplaced(tick(), Expect("target", frame=(-2260, 200, 560, 380))) == []
    elsewhere = Expect("target", frame=(300, 200, 560, 380))
    assert misplaced(tick(), elsewhere) == ["target is not where it was put"]
    raised = Expect("target", under=("sibling",))
    assert misplaced(tick(order="panel target sibling"), raised) == []
    for order in ("sibling panel target", "panel target"):
        assert misplaced(tick(order=order), raised) == ["sibling is not below target"]


def test_ordering_requests_must_stop_after_settling() -> None:
    assert case(ticks(*[GOOD] * 20), [0.1, 0.2])["verdict"] == "pass"
    row = case(ticks(*[GOOD] * 20), [0.1, 0.5, 0.6])
    assert row["verdict"] == "fail" and row["order_calls_after_settle"] == 2


def test_a_panel_must_match_every_display_and_no_other_place() -> None:
    panels = [{"window": 1, "bounds": MAIN["bounds"]}]
    assert misplaced(tick(panels=panels), Expect("target")) == ["1 panels for 2 displays"]
    # The second display has gone and its panel has not.
    stranded = tick(displays=[MAIN], frames={"target": [300.0, 200.0, 560.0, 380.0]})
    stranded["panels"].append({"window": 2, "bounds": SECOND["bounds"]})
    stranded["orders"] = {"1": ["panel", "target"]}
    assert misplaced(stranded, Expect("target")) == ["a panel matches no display"]
    assert misplaced(tick(), Expect(None)) and not misplaced(tick(panels=[]), Expect(None))


def test_physical_input_or_missing_samples_settle_nothing() -> None:
    bad = ticks(*["target panel"] * 20, input_idle=0.0)
    assert case(bad)["verdict"] == "inconclusive"
    # Input does not undo what the samples did show.
    assert case(ticks(*[GOOD] * 20, input_idle=0.0))["verdict"] == "pass"
    few = [t for t in ticks(*[GOOD] * 30) if not 0.5 < t["time"] < 1]
    assert case(few)["verdict"] == "inconclusive"


def test_the_longest_misplacement_counts_unbroken_runs() -> None:
    rows = ticks(GOOD, "target panel", GOOD, "target panel", "target panel", "target panel", GOOD)
    assert longest_misplacement(rows, Expect("target")) == 150
    assert longest_misplacement(ticks(GOOD, "target panel", "target panel"), Expect("target")) == 50


def moved(start: float, end: float, *, stranded: float = 0, shown: bool = True) -> list[Row]:
    rows = []
    for index in range(int(start * 10), int(end * 10)):
        row = tick(index / 10, displays=[MAIN], frames={"target": [300.0, 200.0, 560.0, 380.0]})
        row["orders"] = {"1": ["panel", "target"]}
        if index / 10 < start + stranded:
            row["panels"].append({"window": 2, "bounds": SECOND["bounds"]})
        if not shown:
            row["panels"] = []
        rows.append(row)
    return rows


def test_an_observed_detach_is_timed_from_the_display_change() -> None:
    before = [tick(i / 10) for i in range(10)]
    (row,) = transitions(before + moved(1, 8, stranded=0.5))
    assert row["verdict"] == "pass" and row["recovered_ms"] == 500
    assert (row["displays_before"], row["displays_after"]) == (2, 1)
    (row,) = transitions(before + moved(1, 9, stranded=RECOVERY_S + 1))
    assert row["verdict"] == "fail" and row["problems_seen"] == ["a panel matches no display"]
    (row,) = transitions(before + moved(1, 8, shown=False))
    assert row["verdict"] == "inconclusive" and row["samples_with_panel"] == 0
    assert transitions(before) == []
    # A correct sample or two is no hold, whether hidden or misplaced afterwards.
    (row,) = transitions([*before, *moved(1, 1.2), *moved(1.2, 8, shown=False)])
    assert row["verdict"] == "inconclusive" and row["recovered_ms"] is None
    (row,) = transitions([*before, *moved(1, 2.5), *moved(2.5, 2.6, stranded=1)])
    assert row["verdict"] == "inconclusive"
    # The owner may hide the cursor once it has held.
    (row,) = transitions([*before, *moved(1, 4), *moved(4, 8, shown=False)])
    assert row["verdict"] == "pass"
    # A second change soon after the first belongs to the same event.
    (row,) = transitions(
        [*before, tick(1, displays=[MAIN, {**SECOND, "scale": 0}]), *moved(1.1, 8)]
    )
    assert (row["display_changes"], row["displays_before"], row["displays_after"]) == (2, 2, 1)


def test_recovery_window_does_not_clear_a_later_observer_failure() -> None:
    before = [tick(i / 10) for i in range(10)]
    (row,) = transitions(before + moved(1, 8, stranded=0.5) + moved(8, 9, stranded=1))
    assert row["verdict"] == "fail" and row["recovered_ms"] is None
    assert row["recovery_window_ms"] == 500
    (row,) = transitions(before + moved(1, 8, stranded=RECOVERY_S + 0.2))
    assert row["verdict"] == "fail" and row["recovery_window_ms"] is None


def test_the_parts_of_a_cursor_are_judged_against_the_whole_one() -> None:
    whole, none = {"left": 120.0, "right": 110.0}, {"left": 0.0, "right": 0.0}
    clipped = {"left": 0.0, "right": 108.0}
    assert visible(whole, clipped, none, none) == []
    assert visible(whole, whole, none, none) == ["the cursor shows over the cover"]
    assert visible(whole, none, none, None) == ["the uncovered part of the cursor is missing"]
    assert visible(whole, clipped, none, whole) == ["a cursor shows on the other display"]
    assert visible(whole, clipped, whole, None) == ["the hidden view is not stable"]
    assert "the whole cursor is not visible" in visible(none, none, none, None)


def test_window_clipping_and_cursor_clipping_agree_on_the_other_display() -> None:
    blank = {"left": 0.0, "right": 0.0}
    glyph = {"left": 352.0, "right": 231.0}
    filled = {"left": 4000.0, "right": 4000.0}
    assert smaller_side(glyph, blank, blank, separate=True) == []
    assert smaller_side(glyph, blank, glyph, separate=True) == [
        "the cursor shows over the sibling on a separate Space"
    ]
    assert smaller_side(blank, blank, blank, separate=True)
    assert smaller_side(glyph, filled, blank, separate=True)
    assert smaller_side(glyph, filled, glyph, separate=False) == []
    assert smaller_side(glyph, filled, blank, separate=False)
    assert smaller_side(glyph, blank, glyph, separate=False)


def test_places_fit_a_negative_origin_and_its_shared_edge() -> None:
    at = within(SECOND, MAIN)
    assert at.target == (-2260, 200, 560, 380) and at.cursor == (-1980, 390)
    assert at.bystander == (300, 200, 560, 380)
    # The cover ends at the cursor.
    assert at.cover[0] + at.cover[2] == at.cursor[0]
    places = straddling(SECOND, MAIN)
    assert [places[k].cursor[0] for k in ("left", "right", "seam")] == [-140, 120, 0]
    assert places["left"].target == (-980, 200, 1200, 380)
    assert places["seam"].target[0] < 0 < places["seam"].target[0] + places["seam"].target[2]
    with pytest.raises(Unavailable):
        straddling({**SECOND, "bounds": [-2560.0, -1440.0, 2560.0, 1440.0]}, MAIN)


def test_the_worst_verdict_wins_and_no_result_is_not_a_pass() -> None:
    assert overall(["pass", "inconclusive", "fail"]) == "fail"
    assert overall(["pass", "unavailable"]) == "unavailable"
    assert overall([]) == "inconclusive"


def test_a_real_desktop_needs_consent_and_the_named_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delenv("SKY_BOX", raising=False)
    host = tmp_path / "host"
    host.write_bytes(b"host")
    common = ["run", "--tools", str(tmp_path), "--output", str(tmp_path / "new")]
    common += ["--phase", "primary", "--overlay-host", str(host), "--overlay-sha256", "0" * 64]
    for extra, reason in (([], "--real-desktop"), (["--real-desktop"], "does not match")):
        with pytest.raises(SystemExit):
            parse([*common, *extra])
        assert reason in capsys.readouterr().err
    with pytest.raises(SystemExit):
        parse([*common, "--real-desktop", "--phase", "move", "--pixels"])
    assert "--pixels applies to" in capsys.readouterr().err
    with pytest.raises(Exception, match="outside any repository"):
        new_private(str(Path(__file__).parent / "evidence"))


def test_every_phase_filter_must_match_something() -> None:
    assert select(["1x/reconnect", "1x/external"]) == [
        "virtual-1x/external",
        "virtual-1x/reconnect",
    ]
    assert {"primary", "external", "virtual-2x/reconnect"} <= set(select(None))
    for only in (["typo"], ["primary", "typo"]):
        with pytest.raises(ValueError, match="typo"):
            select(only)


def test_virtual_attach_needs_the_requested_origin_and_backing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    other = {**SECOND, "bounds": [1440, 0, 3200, 2000]}
    layout = {"displays": [other, MAIN]}
    monkeypatch.setattr(panel_guest, "layout", lambda: layout)
    with pytest.raises(Unavailable):
        panel_guest.virtual_layout(2)
    other["bounds"] = [-1600, 0, 1600, 1000]
    with pytest.raises(Unavailable):
        panel_guest.virtual_layout(2)
    assert panel_guest.virtual_layout(1) == layout
    other.update(scale=2, id=5)
    assert panel_guest.virtual_layout(2) == layout
    other["bounds"] = [1440, 0, 1600, 1000]
    with pytest.raises(Unavailable):
        panel_guest.virtual_layout(2)
