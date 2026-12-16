"""Headless counterexamples for the signed, shifted AppShot evidence."""

from copy import deepcopy
from typing import Any

import pytest

from macos_qa.signed_observation import projection, verify_target

FIXTURE = {
    "pid": 42,
    "Owner": {"id": 7, "frame": [-2620, 170, 1800, 500]},
    "display": {"id": 5, "frame": [-2560, 0, 2560, 1440]},
    "button": [-1660, 270, 160, 60],
}
SHOT: dict[str, Any] = {
    "window_id": "7",
    "focused_app": {"pid": 42},
    "capture_scope": "window",
    "image_backend": "screen_capture_kit",
    "display": {"display_id": "5"},
    "accessibility": "available",
    "coverage": {"pixels_complete": True, "semantics_complete": False},
    "bounds": {"space": "desktop_logical", "x": -2560, "y": 170, "width": 1740, "height": 500},
    "elements": [
        {
            "name": "Count Observation",
            "bounds": {"space": "stream_pixels", "x": 450, "y": 50, "width": 80, "height": 30},
        }
    ],
}
IMAGE = {"width": 870, "height": 250, "marker": [450, 50, 530, 80]}


def test_negative_crop_maps_once_and_requires_the_painted_button() -> None:
    assert projection(FIXTURE, SHOT, IMAGE) == ((-1580, 300), {"x": 490, "y": 65})
    # AX and its inverse can agree even when the image is shifted.
    with pytest.raises(AssertionError):
        projection(FIXTURE, SHOT, {**IMAGE, "marker": [480, 50, 560, 80]})
    # Even matching AX and painted edges cannot override AppKit's own position.
    wrong = deepcopy(SHOT)
    wrong["elements"][0]["bounds"]["x"] = 480
    with pytest.raises(AssertionError):
        projection(FIXTURE, wrong, {**IMAGE, "marker": [480, 50, 560, 80]})


@pytest.mark.parametrize(
    ("key", "value"),
    [
        ("capture_scope", "display"),
        ("window_id", "8"),
        ("focused_app", {"pid": 99}),
        ("display", {"display_id": "4"}),
        ("bounds", {**SHOT["bounds"], "x": -2620}),
        ("bounds", {**SHOT["bounds"], "space": "stream_pixels"}),
    ],
)
def test_wrong_owner_output_or_crop_must_fail(key: str, value: object) -> None:
    changed = {**SHOT, key: value}
    with pytest.raises(AssertionError):
        verify_target(FIXTURE, changed)
        projection(FIXTURE, changed, IMAGE)


def test_complete_walk_can_add_a_button_beneath_the_interrupted_wrapper() -> None:
    shot = deepcopy(SHOT)
    shot["coverage"]["semantics_complete"] = True
    wrapper = shot["elements"][0]
    wrapper["role"] = "custom"
    button: dict[str, Any] = {**deepcopy(wrapper), "role": "button"}
    shot["elements"].append(button)
    assert projection(FIXTURE, shot, IMAGE) == projection(FIXTURE, SHOT, IMAGE)
    button["bounds"]["x"] += 1
    with pytest.raises(AssertionError):
        projection(FIXTURE, shot, IMAGE)
