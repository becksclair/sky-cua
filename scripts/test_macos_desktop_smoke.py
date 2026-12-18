"""Headless checks for the live Mac delivery evidence."""

import json
import tarfile
from contextlib import nullcontext
from copy import deepcopy
from pathlib import Path
from typing import Any
from unittest.mock import Mock

import pytest

import macos_desktop_smoke
from macos_qa.delivery import coordinates, verify_click, verify_trace
from macos_qa.gestures import verify_covered, verify_drop, verify_sampling
from macos_qa.installed_gestures import verify_callbacks


@pytest.mark.parametrize("loss", ["front", "hit", "buttons", "modifiers"])
def test_editor_losing_focus_after_initial_capture_never_sends_input(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, loss: str
) -> None:
    from macos_qa import probes, strict_editor

    desktop = Mock()
    desktop.window.side_effect = [11, 12, 13]
    monkeypatch.setattr(strict_editor, "CONTROL", tmp_path)
    monkeypatch.setattr(
        strict_editor,
        "fixture",
        lambda role, *args, **kw: nullcontext(1 if role == "Shortcuts" else 2),
    )
    monkeypatch.setattr(strict_editor, "configure", lambda _: None)
    monkeypatch.setattr(strict_editor, "editor_effects", lambda: [])
    monkeypatch.setattr(strict_editor, "bring_forward", lambda *_: None)
    monkeypatch.setattr(strict_editor.time, "sleep", lambda _: None)

    points: list[tuple[float, ...]] = []

    def sample(*point: float) -> dict[str, Any]:
        state = {
            "windows": [{"id": 11, "bounds": {"X": 1, "Y": 1, "Height": 300, "Width": 500}}],
            "front": 1,
            "hit": 1,
            "buttons": 0,
            "modifiers": 0,
        }
        if point:
            points.append(point)
            if len(points) > 1:
                state[loss] = 99
        return state

    monkeypatch.setattr(probes, "sample", sample)
    monkeypatch.setattr(strict_editor, "sample", sample)
    monkeypatch.setattr(
        strict_editor.Session,
        "action",
        lambda *_args, **_kw: pytest.fail("keyboard dispatch after foreground loss"),
    )
    with pytest.raises(AssertionError):
        strict_editor.editor_keys(desktop, Mock(), probes.Results())
    assert points == [(251, 101)] * 2
    desktop.observe.assert_called_once_with(11)
    desktop.call.assert_called_once_with("session_presence", operation="release")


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


def test_gesture_evidence_requires_a_continuous_trace_through_settlement() -> None:
    trace = [{"time": n / 10} for n in range(1, 10)]
    verify_sampling(trace, 0, 0.4)
    for partial in ([], trace[4:], trace[:-2], trace[:2] + trace[6:]):
        with pytest.raises(AssertionError):
            verify_sampling(partial, 0, 0.4)


@pytest.mark.parametrize("stall", [None, "before", "during", "after"])
def test_gesture_shorter_than_a_tick_keeps_a_continuous_trace(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, stall: str | None
) -> None:
    from macos_qa import gestures

    clock = 100.0
    ticks: list[dict[str, Any]] = []
    monkeypatch.setattr(gestures, "CONTROL", tmp_path)
    watch = tmp_path / "gesture-points"
    stopped = stall == "before"

    def advance(seconds: float) -> None:
        # The cover samples every 45 ms and reports hits only while asked to.
        nonlocal clock
        end = clock + seconds
        while (due := (ticks[-1]["time"] if ticks else 99.99) + 0.045) <= end:
            clock = due
            row = {"time": due, "order": [1], "buttons": 0}
            ticks.append({**row, "hits": [7]} if watch.exists() and not stopped else row)
        clock = end

    monkeypatch.setattr(gestures.time, "time", lambda: clock)
    monkeypatch.setattr(gestures.time, "monotonic", lambda: clock)
    monkeypatch.setattr(gestures.time, "sleep", advance)
    monkeypatch.setattr(gestures, "lines", lambda _: list(ticks))
    saved: dict[str, Any] = {}
    monkeypatch.setattr(gestures, "save", saved.__setitem__)
    state = {"buttons": 0, "front": 7, "pointer": [1, 2]}
    monkeypatch.setattr(gestures, "sample", lambda *_: state)
    sent = []

    def refuse() -> dict[str, Any]:
        nonlocal stopped
        # Start just after a tick and return before the next one.
        sent.append(clock)
        assert clock - ticks[-1]["time"] < 0.02
        stopped = stall == "during"
        advance(0.25 if stopped else 0.02)
        stopped = stall == "after"
        return {"code": "SnapshotStale"}

    def run() -> list[dict[str, Any]]:
        return gestures.measure("refused", [(1.0, 2.0)], state, refuse)[2]

    if stall:
        with pytest.raises(TimeoutError if stall == "before" else AssertionError):
            run()
        assert len(sent) == (stall != "before")
        return
    during = run()
    assert during[0]["time"] <= sent[0] < sent[0] + 0.02 < during[1]["time"]
    assert saved["refused-outcome"]["start"] == sent[0]


def test_drag_needs_both_cover_hits_and_no_transient_disruption() -> None:
    stack, pointer = [3, 2, 1], [41.0, 67.0]
    tick: dict[str, Any] = {
        "active": True,
        "order": stack,
        "pointer": pointer,
        "front": 42,
        "hits": [42, 42],
        "buttons": 0,
    }
    verify_covered([tick], stack, pointer, 42, 2)
    for changed in (
        {"order": [3, 1, 2]},
        {"active": False},
        {"front": 11},
        {"hits": [42]},
        {"hits": [42, 11]},
        {"pointer": [40, 67]},
        {"buttons": 1},
    ):
        with pytest.raises(AssertionError):
            verify_covered([tick, {**tick, **changed}, tick], stack, pointer, 42, 2)


@pytest.mark.parametrize(
    ("operation", "sequence", "flags"),
    [
        ("move", [("entered", 120, 0)], [True, False, False]),
        ("secondary_click", [("secondary", 60, 2), ("menu", 0, 0)], [False, True, False]),
        (
            "drag",
            [("down", 30, 1), ("drag", 45, 1), ("drop", 210, 0), ("finished", 0, 0)],
            [False, False, True],
        ),
    ],
)
def test_native_gesture_needs_one_effect_in_the_right_window(
    operation: str, sequence: list[tuple[str, int, int]], flags: list[bool]
) -> None:
    state = [flags, [False] * 3]
    callbacks = [
        {"event": kind, "x": x, "buttons": buttons, "window": 3} for kind, x, buttons in sequence
    ]
    verify_callbacks(operation, 3, callbacks, state)
    for changed in (
        callbacks[:-1],
        callbacks * 2,
        [*callbacks, {**callbacks[-1], "window": 4}],
        [{**callbacks[0], "x": 1}, *callbacks[1:]],
        [{**callbacks[0], "window": 4}, *callbacks[1:]],
    ):
        with pytest.raises(AssertionError):
            verify_callbacks(operation, 3, changed, state)
    for wrong in ([[False] * 3] * 2, [flags, flags]):
        with pytest.raises(AssertionError):
            verify_callbacks(operation, 3, callbacks, wrong)


def test_mcp_rejects_an_unread_cancellation_reply(monkeypatch: pytest.MonkeyPatch) -> None:
    from _mcp_stdio import McpClient

    client = object.__new__(McpClient)
    monkeypatch.setattr(client, "_write_message", lambda _: None)
    monkeypatch.setattr(client, "_read_message", lambda: {"id": 77, "result": {}})
    with pytest.raises(RuntimeError, match="did not match request 78"):
        client.tools_call(78, "observe", {})


def test_missing_callback_drains_mcp_reply_before_failing(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Any
) -> None:
    from unittest.mock import Mock

    from macos_qa import strict_sessions as sessions

    client = Mock()
    session = sessions.Session(Mock(client=client), Mock(), 1, 2, 3, 4, 5)
    monkeypatch.setattr(session, "measure", lambda label, dispatch, **kwargs: dispatch())
    monkeypatch.setattr(sessions, "wait_for", Mock(side_effect=TimeoutError("no callback")))
    calls = Mock()
    for name in ("submit", "interrupt", "response"):
        monkeypatch.setattr(sessions.cancellation, name, getattr(calls, name))
    with pytest.raises(TimeoutError, match="no callback"):
        session.action(
            "mcp",
            "cancel",
            {},
            "desktop_scroll",
            "scroll",
            strict=True,
            mcp={},
            js={},
            interrupt=tmp_path / "marker",
        )
    assert [call[0] for call in calls.mock_calls] == ["submit", "interrupt", "response"]
    calls.interrupt.assert_called_once_with(client, "cancel")
    calls.response.assert_called_once_with(client)


def test_indexed_receipts_detect_wrong_duplicate_and_unexpected_writes() -> None:
    from macos_qa.indexed import verify_events

    press = {"window": 21, "tag": 1, "event": "press"}
    verify_events([press], 21, "press")
    verify_events([], 21, None)
    for rows in [
        [],
        [press, press],
        [{**press, "tag": 0}],
        [{**press, "window": 22}],
        [{**press, "event": "menu"}],
    ]:
        with pytest.raises(AssertionError):
            verify_events(rows, 21, "press")
    with pytest.raises(AssertionError):
        verify_events([press], 21, None)


def test_dispatch_failure_survives_failed_presence_readback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from macos_qa import strict_sessions as session

    save = Mock()
    monkeypatch.setattr(session, "save", save)
    monkeypatch.setattr(session, "service_pid", lambda: 10)
    monkeypatch.setattr(session, "sample", lambda: {"front": 20})
    monkeypatch.setattr(session.time, "sleep", lambda _: None)
    monkeypatch.setattr(
        session.presence, "record", Mock(side_effect=[None, RuntimeError("no hold")])
    )
    dispatch = Mock(side_effect=AssertionError("request failed"))
    trial = session.Session(Mock(), Mock(), 1, 2, 3, 4, 20)
    with pytest.raises(RuntimeError, match="no hold"):
        trial.measure("control", dispatch, strict=False)
    dispatch.assert_called_once()
    label, record = save.call_args.args
    assert label == "control-failure"
    assert record["before"] == {"front": 20}
    assert "request failed" in record["result"]["failed"]


@pytest.mark.parametrize("hit_test", [True, False])
def test_measure_controls_cover_hit_testing_while_preserving_sampling_gate(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, hit_test: bool
) -> None:
    from macos_qa import gestures

    clock = 100.0
    ticks: list[dict[str, Any]] = []
    watched_points: list[Any] = []
    monkeypatch.setattr(gestures, "CONTROL", tmp_path)
    watch = tmp_path / "gesture-points"

    def advance(seconds: float) -> None:
        nonlocal clock
        end = clock + seconds
        while (due := (ticks[-1]["time"] if ticks else 99.99) + 0.04) <= end:
            clock = due
            row: dict[str, Any] = {"time": due, "order": [1], "buttons": 0, "front": 7}
            if watch.exists():
                pts = json.loads(watch.read_text())
                watched_points.append(pts)
                row["hits"] = [7] * len(pts)
            ticks.append(row)
        clock = end

    monkeypatch.setattr(gestures.time, "time", lambda: clock)
    monkeypatch.setattr(gestures.time, "monotonic", lambda: clock)
    monkeypatch.setattr(gestures.time, "sleep", advance)
    monkeypatch.setattr(gestures, "lines", lambda _: list(ticks))
    saved: dict[str, Any] = {}
    monkeypatch.setattr(gestures, "save", saved.__setitem__)
    state = {"buttons": 0, "front": 7, "pointer": [1, 2]}
    sampled: list[tuple[float, ...]] = []
    monkeypatch.setattr(gestures, "sample", lambda *pt: (sampled.append(pt), state)[1])

    points = [(10.0, 20.0), (160.0, 20.0)]
    result, after, during = gestures.measure(
        "drag",
        points,
        state,
        lambda: (advance(0.05), {"success": True})[1],
        hit_test=hit_test,
    )
    assert result == {"success": True} and after == state
    assert sampled == [points[0]]
    assert watched_points and all(
        pts == ([[10.0, 20.0], [160.0, 20.0]] if hit_test else []) for pts in watched_points
    )
    assert all(t["hits"] == ([7, 7] if hit_test else []) for t in during)
    assert not watch.exists()

    # The < 0.2s continuity invariant still rejects gaps even when hit_test=False.
    with pytest.raises(AssertionError, match="gap during gesture"):
        verify_sampling([{"time": 0.05}, {"time": 0.30}, {"time": 0.85}], 0.0, 0.4)


def test_installed_gestures_disables_hit_testing_only_for_unverified_hit_callers(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from macos_qa import installed_gestures as ig

    calls: list[tuple[str, bool]] = []

    def fake_measure(
        label: str,
        points: list[tuple[float, float]],
        before: dict[str, Any],
        action: Any,
        *,
        hit_test: bool = True,
    ) -> tuple[dict[str, Any], dict[str, Any], list[dict[str, Any]]]:
        calls.append((label, hit_test))
        raise RuntimeError("stop after measure")

    monkeypatch.setattr(ig, "measure", fake_measure)
    monkeypatch.setattr(ig, "command", lambda *_: None)
    monkeypatch.setattr(ig, "bring_forward", lambda *_: None)
    monkeypatch.setattr(ig, "events", lambda: [])
    monkeypatch.setattr(ig, "covered_stack", lambda *_: [9, 2, 1])
    monkeypatch.setattr(
        ig,
        "track_input",
        lambda *_args, **_kw: (
            {"appshot_id": "a", "snapshot_id": "s"},
            [(10.0, 20.0), (160.0, 20.0)],
            {"from_x": 10, "from_y": 20, "to_x": 160, "to_y": 20},
        ),
    )
    monkeypatch.setattr(
        ig,
        "sample",
        lambda *_: {
            "front": 1,
            "hit": 1,
            "pointer": [0, 0],
            "buttons": 0,
            "windows": [
                {
                    "id": 100,
                    "pid": 1,
                    "layer": 0,
                    "title": "Gesture target",
                    "bounds": {"X": 0, "Y": 0, "Width": 300, "Height": 200},
                },
                {
                    "id": 101,
                    "pid": 1,
                    "layer": 1,
                    "title": "Drag obstruction",
                    "bounds": {"X": 50, "Y": 0, "Width": 150, "Height": 200},
                },
            ],
        },
    )

    desktop = Mock()
    target = ig.Target(desktop, Mock(), pid=1, owner=100, sibling=102, cover=9)
    monkeypatch.setattr(ig.Target, "move", lambda *_: {})

    with pytest.raises(RuntimeError, match="stop after measure"):
        target.window_drag("blocked")
    with pytest.raises(RuntimeError, match="stop after measure"):
        target.interrupt_native("close")
    with pytest.raises(RuntimeError, match="stop after measure"):
        target.physical("native-reference-drag", "drag", covered=False)
    with pytest.raises(RuntimeError, match="stop after measure"):
        target.strict_refusal("native-strict-drag", "drag")
    with pytest.raises(RuntimeError, match="stop after measure"):
        ig.cancel_page_drag(target)

    assert calls == [
        ("native-blocked", False),
        ("native-close", False),
        ("native-reference-drag", True),
        ("native-strict-drag", True),
        ("electron-cancel", True),
    ]


def test_fence_percentiles_handles_small_and_benchmark_samples() -> None:
    from macos_qa.fence import percentiles

    assert percentiles([]) == {"n": 0, "p50": None, "p95": None}
    assert percentiles([12.34]) == {"n": 1, "p50": 12.3, "p95": 12.3}
    assert percentiles([30.0, 10.0, 20.0]) == {"n": 3, "p50": 20.0, "p95": 30.0}
    assert percentiles([50.0, 10.0, 40.0, 20.0, 30.0]) == {"n": 5, "p50": 30.0, "p95": 50.0}
    assert percentiles([float(i) for i in range(1, 101)]) == {"n": 100, "p50": 50.0, "p95": 95.0}


def _make_fence_archives(build_dir: Path) -> None:
    package = "sky-cua-darwin-arm64"
    for archive in ("fence-base", package):
        path = build_dir / f"{archive}.tar.gz"
        with tarfile.open(path, "w:gz") as bundle:
            info = tarfile.TarInfo(f"{package}/bin/service")
            info.size = 0
            bundle.addfile(info)


@pytest.mark.parametrize(
    ("base_observation", "expected_flag"),
    [({"confidence": "unverified"}, True), (None, False)],
)
def test_fence_latency_accepts_modern_and_legacy_base_and_honors_repetitions(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    base_observation: dict[str, Any] | None,
    expected_flag: bool,
) -> None:
    from macos_qa import fence

    _make_fence_archives(tmp_path)
    monkeypatch.setattr(fence, "BUILD", tmp_path)
    monkeypatch.setattr(fence, "scene", lambda: nullcontext((10, 20)))
    monkeypatch.setattr(fence, "process", lambda *_args, **_kw: nullcontext(1))
    monkeypatch.setattr(fence, "wait_for", lambda *_args, **_kw: None)
    monkeypatch.setattr(fence.os, "getloadavg", lambda: (0.5, 0.5, 0.5))
    monkeypatch.setattr(fence.time, "sleep", lambda _: None)

    clock = 0.0

    def monotonic() -> float:
        nonlocal clock
        clock += 0.01
        return clock

    monkeypatch.setattr(fence.time, "monotonic", monotonic)

    calls: list[tuple[str, str]] = []

    def fake_rpc(endpoint: Path, method: str, **params: Any) -> dict[str, Any]:
        assert method == "appshot_capture"
        name = endpoint.parent.parent.name
        calls.append((name, params["request_id"]))
        appshot: dict[str, Any] = {"id": params["request_id"]}
        if name == "head":
            appshot["observation"] = {"confidence": "unverified"}
        elif base_observation is not None:
            appshot["observation"] = base_observation
        return {"type": "appshot_capture", "result": {"appshot": appshot}}

    monkeypatch.setattr(fence, "rpc", fake_rpc)
    saved: dict[str, Any] = {}
    monkeypatch.setattr(fence, "save", saved.__setitem__)

    fence.latency(repetitions=5)

    assert len(calls) == 2 * (fence.WARMUP + 5)
    # Alternating order per index: even starts with base, odd starts with head.
    assert [name for name, _ in calls[:4]] == ["base", "head", "head", "base"]
    receipt = saved["fence-latency"]
    assert receipt["base_has_observation"] is expected_flag
    assert receipt["base"]["n"] == 5
    assert receipt["head"]["n"] == 5
    assert receipt["paired_added"]["n"] == 5
    assert not receipt["failures"]


@pytest.mark.parametrize("mode", ["head-missing", "base-flips", "base-invalid"])
def test_fence_latency_rejects_missing_head_or_inconsistent_base_observation(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, mode: str
) -> None:
    from macos_qa import fence

    _make_fence_archives(tmp_path)
    monkeypatch.setattr(fence, "BUILD", tmp_path)
    monkeypatch.setattr(fence, "scene", lambda: nullcontext((10, 20)))
    monkeypatch.setattr(fence, "process", lambda *_args, **_kw: nullcontext(1))
    monkeypatch.setattr(fence, "wait_for", lambda *_args, **_kw: None)
    monkeypatch.setattr(fence.os, "getloadavg", lambda: (0.5, 0.5, 0.5))
    monkeypatch.setattr(fence.time, "sleep", lambda _: None)
    monkeypatch.setattr(fence, "save", lambda *_args: None)

    base_calls = 0

    def fake_rpc(endpoint: Path, _method: str, **params: Any) -> dict[str, Any]:
        nonlocal base_calls
        name = endpoint.parent.parent.name
        appshot: dict[str, Any] = {}
        if name == "head":
            if mode != "head-missing":
                appshot["observation"] = {"confidence": "unverified"}
        else:
            base_calls += 1
            if mode == "base-invalid":
                appshot["observation"] = "bad"
            elif mode == "base-flips" and base_calls == 2:
                appshot["observation"] = {"confidence": "unverified"}
        return {"type": "appshot_capture", "result": {"appshot": appshot}}

    monkeypatch.setattr(fence, "rpc", fake_rpc)
    with pytest.raises(AssertionError):
        fence.latency(repetitions=2)


def test_fence_latency_rejects_zero_repetitions() -> None:
    from macos_qa import fence

    with pytest.raises(ValueError, match="at least one warm repetition"):
        fence.latency(repetitions=0)


def test_smoke_runner_forwards_repetitions_to_appshot_fence(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from macos_qa import fence, packaging, probes

    seen: list[int] = []
    evidence = tmp_path / "evidence"
    evidence.mkdir()
    monkeypatch.setattr(probes, "EVIDENCE", evidence)
    monkeypatch.setattr(macos_desktop_smoke, "CONTROL", tmp_path / "control")
    monkeypatch.setattr(macos_desktop_smoke, "missing_grants", lambda: frozenset())
    monkeypatch.setattr(packaging, "record_archive", lambda: None)
    monkeypatch.setattr(
        fence,
        "run_fence",
        lambda _check, repetitions=5: seen.append(repetitions),
    )

    args = macos_desktop_smoke.parse(["appshot-fence", "--repetitions", "5"])
    macos_desktop_smoke.run_suite("appshot-fence", args)
    assert seen == [5]
