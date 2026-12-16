"""The exclusion check's detector and verdicts, without a display."""

from __future__ import annotations

import sys
from collections.abc import Callable
from contextlib import ExitStack, nullcontext
from functools import cache
from unittest.mock import Mock, patch

import pytest

from macos_qa.scanout import (
    CELL,
    CURSOR,
    GLOW,
    REGION,
    TICKS,
    clean,
    judge,
    measure,
    plan,
    shown,
    verify,
    vnc_response,
)

GREEN = (26, 140, 89)
PINK = (255, 96, 172)


@cache
def picture(tick: int, *, glyph: bool = False, glow: bool = False) -> bytes:
    width, height = REGION[2:]
    rgb = bytearray(bytes(GREEN) * (width * height))

    def fill(x: int, y: int, w: int, h: int, colour: tuple[int, int, int]) -> None:
        for line in range(y - REGION[1], y - REGION[1] + h):
            rgb[(line * width + x) * 3 : (line * width + x + w) * 3] = bytes(colour) * w

    bits = tick << 8 | (tick >> 8 ^ tick ^ 0xA5) & 0xFF
    for index in range(24):
        level = 255 if bits >> (23 - index) & 1 else 0
        x, y = TICKS[0] + index % 8 * CELL, TICKS[1] + index // 8 * CELL
        fill(x, y, CELL, CELL, (level, level, level))
    if glyph:
        fill(CURSOR[0] - 12, CURSOR[1] - 12, 24, 24, (6, 2, 10))
    if glow:
        fill(GLOW[0], GLOW[1], 12, GLOW[3], PINK)
    return bytes(rgb)


def test_preview_needs_both_visible_cover_and_glyph(monkeypatch: pytest.MonkeyPatch) -> None:
    import base64
    import json

    from macos_qa import preview

    def check(pixels: bytes, colour: tuple[int, int, int]) -> None:
        crop = json.dumps({"cover": colour, "rgb": base64.b64encode(pixels).decode()})
        monkeypatch.setattr(preview.subprocess, "check_output", lambda *args, **kwargs: crop)
        preview.witness("sample-1")

    blue = (0, 136, 255)
    both = picture(1234, glyph=True, glow=True)
    check(both, blue)
    with pytest.raises(AssertionError):
        check(picture(1234, glow=True), blue)
    with pytest.raises(AssertionError):
        check(both, GREEN)


@cache
def _measured(tick: int, visible: bool) -> dict[str, object]:
    return measure(picture(tick, glyph=visible, glow=visible))


def shot(cursor: str, *, capture: str = "display", visible: bool = False) -> dict[str, object]:
    row = _measured(1000, visible)
    return {"capture": capture, "cursor": cursor, "started": 49.9, "ended": 50.1, **row}


def frames(*visible: bool) -> list[dict[str, object]]:
    return [_measured(tick, v).copy() for tick, v in zip((998, 1000, 1002), visible, strict=True)]


def test_the_detector_needs_both_parts_and_a_partial_leak_is_not_clean() -> None:
    both = measure(picture(7, glyph=True, glow=True))
    assert shown(both) and not clean(both) and both["tick"] == 7
    for part in ({"glyph": True}, {"glow": True}):
        partial = measure(picture(7, **part))
        assert not shown(partial) and not clean(partial)
    assert clean(measure(picture(7)))


def test_an_image_without_the_stage_has_no_tick() -> None:
    blank = bytes(GREEN) * (REGION[2] * REGION[3])
    assert measure(blank)["tick"] is None
    assert judge({**shot("on"), "tick": None}, frames(True, True, True)).startswith("inconclusive")


@pytest.mark.parametrize(
    ("capture", "presented", "verdict"),
    [
        (lambda: shot("on"), lambda: frames(True, True, True), "pass"),
        (lambda: shot("on", visible=True), lambda: frames(True, True, True), "fail"),
        # A clean capture proves nothing while the cursor was away.
        (lambda: shot("on"), lambda: frames(True, False, True), "inconclusive"),
        (lambda: shot("on"), lambda: frames(True, True, True)[:1], "inconclusive"),
        (lambda: shot("on"), lambda: frames(True, True, True)[1:2], "inconclusive"),
        (lambda: shot("off"), lambda: frames(False, False, False), "pass"),
        (lambda: shot("off"), lambda: frames(False, True, False), "inconclusive"),
        (lambda: shot("shareable", visible=True), lambda: frames(True, True, True), "pass"),
        (lambda: shot("shareable"), lambda: frames(True, True, True), "fail"),
        (lambda: shot("shareable", capture="appshot"), lambda: frames(True, True, True), "pass"),
        (lambda: shot("barrier"), lambda: frames(True, False, True), "pass"),
        (lambda: shot("barrier"), lambda: frames(True, True, True), "fail"),
        (lambda: shot("barrier"), lambda: frames(True, False, False), "fail"),
    ],
)
def test_a_verdict_depends_on_what_the_display_presented(
    capture: Callable[[], dict[str, object]],
    presented: Callable[[], list[dict[str, object]]],
    verdict: str,
) -> None:
    assert judge(capture(), presented()).startswith(verdict)


def test_a_run_that_stopped_before_its_controls_does_not_pass() -> None:
    shots = []
    rows = []
    for index, (capture, cursor) in enumerate(plan(False)):
        tick = 1000 + 100 * index
        visible = {"off": (0, 0, 0), "barrier": (1, 0, 1), "shareable": (1, 1, 1)}[cursor]
        pixels = capture == "display" and cursor == "shareable"
        shots.append(
            {
                "capture": capture,
                "cursor": cursor,
                "started": tick / 20 - 0.1,
                "ended": tick / 20 + 0.1,
                **measure(picture(tick, glyph=pixels, glow=pixels)),
            }
        )
        for at, v in zip((tick - 2, tick, tick + 2), visible, strict=True):
            rows.append(measure(picture(at, glyph=bool(v), glow=bool(v))))
    report = {"capabilities": {"capture_exclusion": False}, "shots": shots}
    assert verify(report, rows)["pass"]
    assert not verify({**report, "shots": shots[:22]}, rows)["pass"]
    assert not verify({"shots": shots[:10]}, rows)["pass"]


@pytest.mark.skipif(sys.platform != "darwin", reason="uses CommonCrypto")
def test_the_display_password_is_answered_in_process() -> None:
    # A made-up password. The expected bytes came from OpenSSL's DES-ECB.
    assert vnc_response("dummykey", bytes(range(16))).hex() == "2d2f40e4d0f564add29a393481c6c343"


@pytest.mark.parametrize("connected", [22, 23])
def test_exclusion_uses_the_installed_daemon_without_a_synthetic_cursor(connected: int) -> None:
    from macos_qa import exclusion

    spawn = Mock(return_value=nullcontext(22))
    with (
        patch.multiple(
            exclusion,
            process=spawn,
            environment=Mock(return_value={}),
            wait_for=Mock(),
            installed_client=Mock(),
            Desktop=Mock(),
            service_pid=Mock(return_value=connected),
            executable=Mock(return_value=str(exclusion.SERVICE)),
        ),
        ExitStack() as stack,
        nullcontext() if connected == 22 else pytest.raises(AssertionError),
    ):
        exclusion.installed_desktop(stack)
    spawn.assert_called_once_with(
        "daemon",
        [str(exclusion.SERVICE), "daemon"],
        env={"SKY_CUA_SCREENSHOT_CURSOR": "off"},
        cwd=exclusion.RUNTIME,
    )
