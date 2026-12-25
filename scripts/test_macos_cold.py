"""Headless checks for the cold-start evidence rules."""

from copy import deepcopy
from typing import Any

import pytest

from macos_qa.cold import at_rest, verify_coverage, verify_covered, verify_undisturbed

COVER, TARGET = 9, 7


def tick(time: float, clicks: int | None = 0) -> dict[str, Any]:
    def window(id_: int, pid: int, title: str, x: int, size: int) -> dict[str, Any]:
        bounds = {"X": x, "Y": x, "Width": size, "Height": size}
        return {"id": id_, "pid": pid, "alpha": 1, "title": title, "bounds": bounds}

    windows = [window(1, COVER, "Cold cover", 0, 900)]
    if clicks is not None:
        windows += [
            window(2, TARGET, "SkySibling clicks=0 states=visible", 200, 300),
            window(3, TARGET, f"SkyTarget clicks={clicks} states=visible", 100, 400),
        ]
    return {"time": time, "active": True, "pointer": [1, 2], "windows": windows}


def test_cover_must_hold_from_before_the_first_window() -> None:
    trace = [tick(0, None), tick(0.1), tick(0.2)]
    assert verify_covered(trace, COVER, TARGET)["samples"] == 3
    with pytest.raises(AssertionError, match="not sampled before"):
        verify_covered(trace[1:], COVER, TARGET)
    with pytest.raises(AssertionError, match="gap"):
        verify_covered([*trace, tick(0.6)], COVER, TARGET)

    raised, outside, uncovered, moved = (deepcopy(trace) for _ in range(4))
    raised[1]["windows"].insert(0, raised[1]["windows"].pop())
    outside[1]["windows"][2]["bounds"]["X"] = 600
    uncovered[1]["windows"].pop(0)
    moved[1]["windows"][0]["bounds"]["Y"] = 30
    for exposed in (raised, outside, uncovered, moved):
        with pytest.raises(AssertionError, match="exposed"):
            verify_covered(exposed, COVER, TARGET)


def test_a_window_that_is_still_opening_is_not_at_rest() -> None:
    opening = tick(0)
    opening["windows"][1]["bounds"]["Width"] = 298
    still = [tick(0.1 * at) for at in range(1, 8)]
    assert not at_rest([], TARGET)
    assert not at_rest([tick(0.1 * at, None) for at in range(8)], TARGET)
    assert not at_rest([opening, *still[:5]], TARGET)
    assert at_rest([opening, *still], TARGET)


def test_only_the_expected_press_may_change_anything() -> None:
    def check(*ticks: dict[str, Any], presses: int = 1) -> None:
        verify_undisturbed(list(ticks), COVER, TARGET, 3, presses=presses, until=0.2)

    check(tick(0), tick(0.1, 1), tick(0.2, 1))
    check(tick(0), tick(0.1), tick(0.2), presses=0)

    sibling = tick(0.1)
    sibling["windows"][1]["title"] = "SkySibling clicks=1 states=visible"
    reordered = tick(0.1)
    reordered["windows"].reverse()
    for wrong in (
        [tick(0), tick(0.1), tick(0.2)],
        [tick(0), tick(0.1, 2), tick(0.2, 2)],
        [tick(0), tick(0.1, 1), tick(0.15, 2), tick(0.2, 2)],
        [tick(0), tick(0.1, 1)],
        [tick(0), tick(0.3, 1)],
        [tick(0), sibling, tick(0.2, 1)],
        [tick(0), reordered, tick(0.2, 1)],
        [tick(0), {**tick(0.1), "active": False}, tick(0.2, 1)],
        [tick(0), {**tick(0.1), "pointer": [5, 5]}, tick(0.2, 1)],
    ):
        with pytest.raises(AssertionError):
            check(*wrong)
    with pytest.raises(AssertionError):
        check(tick(0), tick(0.1, 1), tick(0.2, 1), presses=0)


def test_an_unusable_page_cannot_be_called_complete() -> None:
    content, actions = "AccessibilityWebContentMissing", "AccessibilityWebActionsMissing"

    def shot(complete: bool, button: list[str] | None, *codes: str) -> dict[str, Any]:
        element = {
            "role": "button",
            "name": "Increment fixture",
            "semantic_actions": button,
        }
        return {
            "coverage": {"semantics_complete": complete},
            "diagnostics": [{"code": code} for code in codes],
            "elements": [] if button is None else [element],
        }

    assert verify_coverage(shot(True, ["click"])) is None
    assert verify_coverage(shot(False, None, content)) == content
    assert verify_coverage(shot(False, ["focus"], actions)) == actions
    for wrong in (
        shot(True, None),
        shot(True, ["focus"]),
        shot(True, None, content),
        shot(False, ["focus"], content),
        shot(False, ["click"], actions),
    ):
        with pytest.raises(AssertionError):
            verify_coverage(wrong)
