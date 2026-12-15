"""Headless checks for the live Mac delivery evidence."""

from copy import deepcopy
from typing import Any

import pytest

import macos_desktop_smoke
from macos_qa.delivery import coordinates, verify_click, verify_trace
from macos_qa.gestures import verify_drop


def test_guest_checks_refuse_a_personal_desktop(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("SKY_BOX", raising=False)
    with pytest.raises(SystemExit, match="through sky-box test"):
        macos_desktop_smoke.main()


def test_typing_waits_for_the_installed_service_grants(monkeypatch: pytest.MonkeyPatch) -> None:
    from macos_qa import cua

    def missing_grant(suite: str) -> int:
        assert suite == "cua"
        raise PermissionError("missing Accessibility")

    def unexpected_typing(*args: object) -> None:
        pytest.fail("attempted typing before the installed service preflight")

    monkeypatch.setattr(cua, "install", lambda: None)
    monkeypatch.setattr(cua, "restart_service", lambda: None)
    monkeypatch.setattr(cua, "start_service", missing_grant)
    monkeypatch.setattr(cua, "desktop_typing", unexpected_typing)
    with pytest.raises(PermissionError, match="missing Accessibility"):
        cua.run_cua("cua")


@pytest.mark.parametrize(
    ("space", "x", "y", "width", "height"),
    [("desktop_logical", -70, 50, 20, 20), ("stream_pixels", 45, 45, 30, 30)],
)
def test_click_maps_observed_bounds_using_the_model_image(
    space: str, x: int, y: int, width: int, height: int
) -> None:
    frame = {"space": "desktop_logical", "x": -100, "y": 20, "width": 600, "height": 400}
    rect = {"space": space, "x": x, "y": y, "width": width, "height": height}
    assert coordinates(frame, rect, 900, 600) == ((-60, 60), {"x": 60, "y": 60})
    assert coordinates(frame, rect, 900, 600, offset=(0.75, 0.25)) == (
        (-55, 55),
        {"x": 67.5, "y": 52.5},
    )


def test_drag_destination_uses_the_same_scaled_image_space() -> None:
    track = {"space": "stream_pixels", "x": 510, "width": 360}
    token = {"space": "stream_pixels", "x": 780, "width": 90}
    verify_drop(track, token)
    with pytest.raises(AssertionError):
        verify_drop(track, {**token, "x": 690})
    with pytest.raises(AssertionError):
        verify_drop(track, {**token, "space": "desktop_logical"})


def sample() -> dict[str, Any]:
    return {
        "pointer": [12, 14],
        "front": 9,
        "hit": 9,
        "windows": [
            {"pid": 9, "id": 1, "layer": 0, "title": "Cover 0"},
            {"pid": 7, "id": 2, "layer": 0, "title": "SkySibling clicks=0 backs=0"},
            {"pid": 7, "id": 3, "layer": 0, "title": "SkyTarget clicks=0 backs=0"},
        ],
    }


def test_only_the_named_window_may_change_exactly_once() -> None:
    before = sample()
    good = sample()
    previous = "SkyTarget clicks=0 backs=0"
    expected = "SkyTarget clicks=1 backs=0"
    good["windows"][2]["title"] = expected
    verify_click(before, good, 3, 2, 9, previous, expected)

    reordered = deepcopy(good)
    reordered["windows"].reverse()
    duplicate = deepcopy(good)
    duplicate["windows"][2]["title"] = "SkyTarget clicks=2 backs=0"
    for wrong in [
        before,
        duplicate,
        reordered,
        {**good, "front": 7},
        {**good, "hit": 7},
        {**good, "pointer": [10, 10]},
    ]:
        with pytest.raises(AssertionError):
            verify_click(before, wrong, 3, 2, 9, previous, expected)

    for index in (0, 1):
        changed = deepcopy(good)
        changed["windows"][index]["title"] += " changed"
        with pytest.raises(AssertionError):
            verify_click(before, changed, 3, 2, 9, previous, expected)


def test_stack_must_preserve_the_cover_and_sibling_even_if_the_click_lands() -> None:
    before = sample()
    after = sample()
    previous = "SkyTarget clicks=0 backs=0"
    expected = "SkyTarget clicks=1 backs=0"
    after["windows"][2]["title"] = expected
    # A raise over the sibling alone leaves both the hit and foreground intact.
    after["windows"].insert(1, after["windows"].pop())
    with pytest.raises(AssertionError):
        verify_click(before, after, 3, 2, 9, previous, expected)
    # Merely putting the cover back does not recreate the original test.
    invalid_start = deepcopy(before)
    invalid_start["windows"].insert(1, invalid_start["windows"].pop())
    with pytest.raises(AssertionError):
        verify_click(invalid_start, after, 3, 2, 9, previous, expected)
    after["windows"].insert(0, after["windows"].pop(1))
    after["hit"] = 7
    with pytest.raises(AssertionError):
        verify_click(before, after, 3, 2, 9, previous, expected)


def test_transient_disturbance_cannot_be_hidden_by_restoring_the_stack() -> None:
    order = [1, 2, 3]
    point = [12.0, 14.0]
    tick: dict[str, Any] = {"time": 0.1, "active": True, "order": order, "pointer": point}
    last = {**tick, "time": 0.6}

    def check(*ticks: dict[str, Any]) -> None:
        verify_trace(list(ticks), order, point, returned=0.2, settling=0.4)

    check(tick, last)
    for incomplete in ([], [last], [tick], [tick, {**tick, "time": 0.3}]):
        with pytest.raises(AssertionError, match="missing samples"):
            check(*incomplete)
    for disturbance in ({"active": False}, {"order": [3, 1, 2]}, {"pointer": [12, 15]}):
        with pytest.raises(AssertionError):
            check(tick, {**tick, "time": 0.3, **disturbance}, last)
