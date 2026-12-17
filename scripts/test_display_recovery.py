"""Headless regressions for display evidence. Hardware still needs an operator."""

from pathlib import Path
from typing import Any
from unittest.mock import Mock, call

import pytest

from macos_qa import display_recovery, probes
from macos_qa.display_recovery import panels_match, verify_layout, verify_pixels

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


def test_mixed_scale_requires_native_pixels_on_each_output() -> None:
    frame: list[float] = [100, 150, 360, 232]
    verify_pixels(frame, 2, [720, 464])
    verify_pixels([-480, 150, 360, 232], 1, [360, 232])
    for size in ([360, 232], [720, 463]):
        with pytest.raises(AssertionError):
            verify_pixels(frame, 2, size)


def test_one_live_panel_per_screen_after_detach_and_reconnect() -> None:
    p, e = PRIMARY["frame"], EXTERNAL["frame"]
    assert panels_match({"screens": [PRIMARY], "panels": [p]})
    assert not panels_match({"screens": [PRIMARY], "panels": [p, e]})
    for panels in ([p], [p, p], [p, e, e]):
        assert not panels_match({"screens": [PRIMARY, EXTERNAL], "panels": panels})
    assert panels_match({"screens": [PRIMARY, EXTERNAL], "panels": [e, p]})


@pytest.mark.parametrize("event,down,settled", [(320, 320, 172), (330, 320, 320), (320, 182, 320)])
def test_click_records_delivery_before_rejecting_pointer_mismatch(
    monkeypatch: pytest.MonkeyPatch, event: int, down: int, settled: int
) -> None:
    run = Mock(count=4, pid=11, ids=iter([10]))
    run.observe.return_value = ({}, (320, 592))
    before = {"frame": [100, 440, 360, 232], "pointer": [172, 509], "ax_hit": {"pid": 42}}
    run.target.hit.side_effect = [
        before,
        {
            **before,
            "pointer": [settled, 592],
            "down": {"event": [event, 592], "pointer": [down, 592]},
            "order": ["Target"],
        },
    ]
    run.target.read.return_value = {"presses": 5, "panels": [], "screens": []}
    run.client.tools_call.return_value = {}
    monkeypatch.setattr(display_recovery, "service_pid", lambda _: 11)
    monkeypatch.setattr(display_recovery, "time", Mock())
    monkeypatch.setattr(
        display_recovery,
        "grouped_structured_result",
        lambda _: {"success": True, "agent_cursor": {"visible": True}},
    )
    with pytest.raises(AssertionError, match="click position"):
        display_recovery.Run.click(run, PRIMARY)
    run.client.tools_call.assert_called_once()
    run.record.assert_called_once()
    assert run.record.call_args.args == ("click-mismatch",)
    fields = run.record.call_args.kwargs
    assert (fields["target"], fields["decoy"]) == (5, 0)
    assert fields["down"] == {"event": [event, 592], "pointer": [down, 592]}
    assert fields["pointer"] == [settled, 592]


def test_pointer_moved_during_observe_stops_before_click() -> None:
    run = Mock()
    run.observe.return_value = ({}, (320, 592))
    run.target.hit.return_value = {"pointer": [182, 511]}
    with pytest.raises(AssertionError, match=r"pointer moved.*187, 510.*182, 511"):
        display_recovery.Run.click(run, PRIMARY, handoff=[187, 510])
    run.client.tools_call.assert_not_called()


def test_reconnect_waits_for_saved_arrangement(tmp_path: Path) -> None:
    def state(*screens: dict[str, Any]) -> dict[str, Any]:
        return {"screens": screens, "panels": [s["frame"] for s in screens], "overlay_pid": 9}

    run = Mock(output=tmp_path, pid=10)
    run.target.proc.pid = 11
    run.target.window = 12
    single = state(PRIMARY)
    transient = state(PRIMARY, {**EXTERNAL, "frame": [1728, 0, 2560, 1440]})
    restored = state(PRIMARY, EXTERNAL)
    run.target.read.side_effect = [single, single, transient, transient, restored, restored]
    run.displays.return_value = [display(0, PRIMARY), display(1, EXTERNAL)]
    display_recovery.Run.transition(run, "reconnect", [PRIMARY, EXTERNAL], 10)
    assert run.mock_calls[0] == call.cursor("show")
    assert run.target.read.call_count == 6
    assert (tmp_path / "ready-reconnect.json").is_file()


@pytest.mark.parametrize("phase", ["guest", "manual-lock"])
def test_guest_settles_after_first_capture_before_input(
    monkeypatch: pytest.MonkeyPatch, phase: str
) -> None:
    run = Mock()
    run.target.read.return_value = {"active": False}
    run.layout.return_value = [PRIMARY]
    monkeypatch.setattr(display_recovery, "let_sharing_notice_pass", run.notice)
    run.click.side_effect = StopIteration
    with pytest.raises(StopIteration):
        display_recovery.Run.exercise(run, phase, 0)
    run.assert_has_calls(
        [
            call.target.place(100, 150),
            call.observe(PRIMARY),
            call.notice(),
            call.counts(),
            call.target.read(),
            call.record("first-capture", active=False, target=0, decoy=0),
            call.target.place(100, 150),
            call.click(PRIMARY),
        ]
    )
    run.click.assert_called_once_with(PRIMARY)


@pytest.mark.parametrize("capture", ["available", "CaptureUnavailable"])
def test_manual_return_waits_for_unlock_and_continue(
    monkeypatch: pytest.MonkeyPatch, capture: str
) -> None:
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
    handoff = Mock(return_value=[172, 509])
    monkeypatch.setattr(display_recovery, "wait_for_handoff", handoff)
    display_recovery.manual_return(run, PRIMARY)
    rpc.assert_called_once_with(
        run.socket,
        "appshot_capture",
        request_id="locked-fixture",
        target={"pid": 12, "window_id": "34"},
        flags={"include_ax_text": False},
    )
    run.target.hit.assert_called_once_with(672, 219)
    assert run.record.call_args_list == [
        call("ready-lock"),
        call("locked", fixture_capture=capture, input="withheld"),
        call("ready-continue"),
    ]
    handoff.assert_called_once_with(run)
    run.click.assert_called_once_with(PRIMARY, handoff=[172, 509])
    assert run.mock_calls[-1] == call.click(PRIMARY, handoff=[172, 509])


@pytest.mark.parametrize("keeps_moving", [False, True])
def test_manual_handoff_needs_continuous_stillness(
    monkeypatch: pytest.MonkeyPatch, keeps_moving: bool
) -> None:
    now = 0.0
    clock = Mock()
    clock.monotonic.side_effect = lambda: now

    def advance(seconds: float) -> None:
        nonlocal now
        now += seconds

    def sample() -> dict[str, Any]:
        x = now if keeps_moving or now < 0.75 else 2
        return {"active": True, "locked": False, "pointer": [x, 509], "buttons": 0, "modifiers": 0}

    clock.sleep.side_effect = advance
    monkeypatch.setattr(display_recovery, "time", clock)
    monkeypatch.setattr(probes, "time", clock)
    run = Mock()
    run.target.read.side_effect = sample
    if keeps_moving:
        with pytest.raises(TimeoutError, match="still pointer"):
            display_recovery.wait_for_handoff(run)
        assert now < 16
    else:
        assert display_recovery.wait_for_handoff(run) == [2, 509]
        assert 1.75 <= now < 2
    run.observe.assert_not_called()
    run.click.assert_not_called()


def test_absent_guest_operator_times_out_without_capture_or_input(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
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
