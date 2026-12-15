"""Headless regressions for display evidence. Hardware still needs an operator."""

from typing import Any

import pytest

from macos_qa.display_recovery import panels_match, verify_layout

PRIMARY = {"id": "1", "frame": [0, 0, 1728, 1117], "scale": 2}
EXTERNAL = {"id": "7", "frame": [-2560, 0, 2560, 1440], "scale": 1}


def display(index: int, screen: dict[str, Any]) -> dict[str, Any]:
    x, y, w, h = screen["frame"]
    return {
        "display_id": screen["id"],
        "primary": index == 0,
        "index": index,
        "logical_rect": {"space": "desktop_logical", "x": x, "y": y, "width": w, "height": h},
        "pixel_size": {"width": w * screen["scale"], "height": h * screen["scale"]},
        "scale_factor": screen["scale"],
    }


def test_reenumeration_uses_current_ids_frames_and_backing_scale() -> None:
    primary, external = display(0, PRIMARY), display(1, EXTERNAL)
    verify_layout([primary, external], [PRIMARY, EXTERNAL])
    verify_layout([primary], [PRIMARY])
    replaced = {**EXTERNAL, "id": "21"}
    verify_layout([primary, display(1, replaced)], [PRIMARY, replaced])
    for screens in (
        [PRIMARY],
        [PRIMARY, replaced],
        [PRIMARY, {**EXTERNAL, "frame": [1728, 0, 2560, 1440]}],
        [PRIMARY, {**EXTERNAL, "scale": 2}],
    ):
        with pytest.raises(AssertionError):
            verify_layout([primary, external], screens)


def test_one_live_panel_per_screen_after_detach_and_reconnect() -> None:
    p, e = PRIMARY["frame"], EXTERNAL["frame"]
    assert panels_match({"screens": [PRIMARY], "panels": [p]})
    assert not panels_match({"screens": [PRIMARY], "panels": [p, e]})
    for panels in ([p], [p, p], [p, e, e]):
        assert not panels_match({"screens": [PRIMARY, EXTERNAL], "panels": panels})
    assert panels_match({"screens": [PRIMARY, EXTERNAL], "panels": [e, p]})


@pytest.mark.parametrize("capture", ["available", "CaptureUnavailable"])
def test_manual_return_waits_for_unlock_and_continue(
    monkeypatch: pytest.MonkeyPatch, capture: str
) -> None:
    from unittest.mock import Mock, call

    from macos_qa import display_recovery

    run = Mock()
    run.count = 4
    run.target.proc.pid = 12
    run.target.window = 34
    run.target.read.side_effect = [
        {"locked": False},  # ready
        {"locked": True},
        {"locked": True},  # exact-window status sampled
        {"locked": True},
        {"locked": False},
        {"active": True},
        {"frame": [600, 150, 360, 232]},  # install Continue
        {"locked": False, "continued": False},
        {"locked": False, "continued": True},
        {"downs": 5, "presses": 4},
    ]
    run.target.hit.return_value = {"blue": True}
    reply = (
        {
            "type": "appshot_capture",
            "result": {"capture_scope": "window", "application": {"pid": 12, "window_id": "34"}},
        }
        if capture == "available"
        else {"type": "error", "code": capture}
    )
    rpc = Mock(return_value=reply)
    monkeypatch.setattr(display_recovery, "rpc", rpc)
    display_recovery.manual_return(run, PRIMARY)
    rpc.assert_called_once_with(
        run.socket,
        "appshot_capture",
        request_id="locked-fixture",
        target={"pid": 12, "window_id": "34"},
        flags={"include_ax_text": False},
    )
    assert run.mock_calls == [
        call.cursor("hide"),
        call.record("ready-lock"),
        call.target.read("session"),
        call.target.read("session"),
        call.target.read("session"),
        call.record("locked", fixture_capture=capture, input="withheld"),
        call.target.read("session"),
        call.target.read("session"),
        call.counts(),
        call.target.read(),
        call.target.read("resume"),
        call.target.hit(672, 219),
        call.record("ready-continue"),
        call.target.read("session"),
        call.target.read("session"),
        call.target.read(),
        call.counts(),
        call.click(PRIMARY),
    ]


def test_absent_guest_operator_times_out_without_capture_or_input(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from unittest.mock import Mock, call

    from macos_qa import display_recovery, probes

    run = Mock()
    run.target.read.return_value = {"locked": False}
    clock = Mock()
    clock.monotonic.side_effect = [0, 299, 301]
    monkeypatch.setattr(probes, "time", clock)
    rpc = Mock()
    monkeypatch.setattr(display_recovery, "rpc", rpc)
    with pytest.raises(TimeoutError, match="manual guest lock"):
        display_recovery.manual_return(run, PRIMARY)
    rpc.assert_not_called()
    assert run.mock_calls == [
        call.cursor("hide"),
        call.record("ready-lock"),
        call.target.read("session"),
        call.target.read("session"),
    ]
