"""Offline faults and timing arithmetic. No macOS or model required."""

import json
from pathlib import Path
from unittest.mock import patch

import pytest

from effect_trace import BASELINE, Trace, compare, join_markers, report, summarize, validate

MS = 1_000_000
KEY = "mcp/covered/single/warm/none/visible"


def trial(run: int = 1, pair: int = 1, mode: str = "visible", wait: int = 0) -> Trace:
    trace = Trace(run)
    trace.mark(
        "attempt",
        0,
        pair=pair,
        mode=mode,
        case="covered",
        strategy="single",
        client="mcp",
        temperature="warm",
        planner="none",
    )
    trace.step = 1
    for ns, event in enumerate(
        (
            "observe",
            "capture_start",
            "ax_start",
            "frame",
            "ax_end",
            "observed",
            "command",
            "submit",
            "callback",
            "effect",
            "returned",
            "verify",
            "response",
            "finish",
        ),
        1,
    ):
        trace.mark(event, (ns + (wait if ns >= 9 else 0)) * MS)
    return trace


def test_overlapping_capture_and_ax_and_injected_wait(tmp_path: Path) -> None:
    trace = trial(wait=91)
    trace.mark("ipc", 12 * MS, bytes=142)
    trace.export(tmp_path / "events")
    assert report(tmp_path / "events") == summarize(trace.rows[::-1])
    group = report(tmp_path / "events")["groups"][KEY]
    assert group["counts"]["ipc_bytes"] == 142
    metrics = group["metrics"]
    assert metrics["capture"]["p50_ms"] == metrics["ax"]["p50_ms"] == 2
    assert metrics["observation"]["p50_ms"] == 5
    assert metrics["verified"]["p50_ms"] == 11 + 91
    assert metrics["first_effect"]["p50_ms"] == 9 + 91
    assert metrics["submit_to_effect"]["p50_ms"] == 2 + 91


@pytest.mark.parametrize(
    ("fault", "reason"),
    [
        ("drop", "incomplete"),
        ("extra", "extra"),
        ("false", "false_success"),
        ("move", "stale"),
        ("late", "late"),
        ("wrong_target", "wrong_target"),
        ("mismatch", "uncorrelated"),
        ("skip", "skipped"),
        ("indeterminate", "indeterminate"),
        ("reverse", "invalid_order"),
        ("missing_stages", "incomplete"),
    ],
)
def test_bad_runs_stay_in_denominator(fault: str, reason: str) -> None:
    trace = trial(2, 2)
    if fault == "drop":
        trace.rows.pop()
    elif fault == "extra":
        trace.mark("effect")
    elif fault == "false":
        trace.rows = [row for row in trace.rows if row["event"] != "effect"]
    elif fault == "move":
        trace.rows[0]["case"] = "moved"
        trace.mark("moved")
    elif fault == "mismatch":
        trace.rows[5]["obs"] += 1
    elif fault == "reverse":
        trace.rows[10]["ns"] = 0
    elif fault == "missing_stages":
        trace.rows[0]["stages"] = "on"
    else:
        trace.mark(reason)
    summary = summarize(trial().rows + trace.rows + trial(3, 3).rows[:1])
    assert summary["attempts"] == 3
    assert summary["outcomes"]["success"] == 1
    assert summary["outcomes"][reason] >= 1
    assert summary["groups"][KEY]["metrics"]["first_effect"]["n"] == 1


def test_releases_are_measured_even_after_cancellation() -> None:
    trace = trial()
    trace.mark("cancelled", 15 * MS)
    trace.mark("stop", 14 * MS)
    trace.mark("release", 16 * MS)
    trace.mark("release", 30 * MS)
    group = summarize(trace.rows)["groups"][KEY]
    assert group["failures"] == {"cancelled": 1}
    assert group["metrics"]["stop_to_release"]["p50_ms"] == 16


def test_closed_schema(tmp_path: Path) -> None:
    for fields in (
        {"payload": "private"},
        {"run": True},
        {"ns": -1},
        {"case": "private"},
        {"v": 2},
        {"bytes": "private"},
        {"event": "private"},
        {"clock": "wall"},
    ):
        with pytest.raises(ValueError):
            validate({**trial().rows[0], **fields})
    trace = trial()
    trace.rows[-1]["text"] = "private"
    with pytest.raises(ValueError):
        trace.export(tmp_path / "events")
    assert not (tmp_path / "events").exists()


def test_deferred_renderer_joins_by_dispatch_in_one_daemon_only() -> None:
    first = trial()
    second = trial(2, 2)
    for row in second.rows:
        row["ns"] += 20 * MS
    dispatch = dict(first.rows[1], event="dispatch", call=23, ns=8 * MS)
    present = dict(dispatch, event="present", ns=29 * MS)
    publish = dict(dispatch, event="cursor_publish", ns=9 * MS)
    receive = dict(publish, event="cursor_receive", ns=10 * MS)
    draw = dict(publish, event="cursor_draw", ns=27 * MS)
    joined = join_markers([first, second], [present, draw, receive, publish, dispatch])
    assert (
        summarize(first.rows + joined.rows)["groups"][KEY]["metrics"]["receive_to_draw"]["p50_ms"]
        == 17
    )
    assert len(second.rows) == 15
    assert (
        summarize(first.rows + joined.rows)["groups"][KEY]["metrics"]["publish_to_present"][
            "p50_ms"
        ]
        == 20
    )
    with pytest.raises(ValueError, match="unmatched"):
        join_markers([second], [present])
    with pytest.raises(ValueError, match="ambiguous"):
        join_markers([trial()], [dispatch, dispatch])
    with pytest.raises(ValueError, match="ambiguous"):
        join_markers([trial(), trial(2)], [dispatch])


def test_provider_is_independent_of_guest_and_host_clocks() -> None:
    trace = trial()
    trace.rows[0]["planner"] = "simulated"
    trace.rows.extend(
        dict(trace.rows[1], clock=clock, event=event, ns=t * MS)
        for clock, event, t in [
            ("provider", "planner_send", 0),
            ("provider", "first_output", 8),
            ("host", "command", 500),
        ]
    )
    group = next(iter(summarize(trace.rows)["groups"].values()))
    assert group["metrics"]["provider_first_output"]["p50_ms"] == 8
    assert "provider_planner" not in group["metrics"]
    assert group["metrics"]["first_effect"]["p50_ms"] == 9


def test_matched_quantiles_ignore_failed_pairs_only_in_latency() -> None:
    rows = []
    for pair in range(1, 102):
        rows.extend(trial(pair, pair, wait=pair).rows)
        control = trial(200 + pair, pair, "hidden")
        if pair == 101:
            control.rows.pop()
        rows.extend(control.rows)
    result = summarize(rows)
    assert result["attempts"] == 202
    assert result["groups"][KEY]["minus_hidden"]["verified"] == {
        "n": 100,
        "p50_ms": 50,
        "p95_ms": 95,
        "exploratory": False,
    }
    assert summarize(rows[:30])["groups"][KEY]["minus_hidden"]["verified"]["exploratory"]


def test_comparison_pins_archive_settings_and_pair(tmp_path: Path) -> None:
    def write(name: str, digest: str, wait: int, block: int) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "archive.json").write_text(json.dumps({"sha256": digest}))
        (root / "conditions.json").write_text(
            json.dumps({"protocol": 1, "thermal": 0, "thermal_end": 0})
        )
        trace = trial(wait=wait)
        trace.rows[0]["block"] = block
        path = root / "effects.jsonl"
        trace.export(path)
        return path

    old = write("old", BASELINE, 201, 1)
    new = write("new", "a" * 64, 1, 1)
    unmatched = write("other", "a" * 64, 0, 2)
    result = compare([old], [unmatched, new])
    assert result["candidate"]["attempts"] == 2
    assert result["candidate_minus_baseline"][KEY]["verified"] == {
        "n": 1,
        "p50_ms": -200,
        "p95_ms": -200,
        "exploratory": True,
    }
    with pytest.raises(ValueError, match="archive"):
        compare([new], [old])
    with pytest.raises(ValueError, match="duplicate"):
        compare([old], [new, new])
    new.with_name("conditions.json").write_text("{}")
    with pytest.raises(ValueError, match="conditions"):
        compare([old], [new])


def test_real_evaluator_rejects_claims_against_independent_ledger() -> None:
    from macos_qa.effects import evaluate

    hit = {"owner": True, "key": 0, "callback": 10, "ns": 11}
    for hits, code, moved, reason in [
        ([], None, False, "false_success"),
        ([hit, hit], None, False, "extra"),
        ([{**hit, "owner": False}], None, False, "wrong_target"),
        ([{**hit, "key": 3}], None, False, "wrong_target"),
        ([hit], "SnapshotStale", False, "indeterminate"),
        ([], "SnapshotStale", True, "refusal"),
        ([], "Cancelled", False, "cancelled"),
        ([], "SKY_CUA_ACTION_OUTCOME_UNKNOWN", False, "indeterminate"),
        ([], "SKY_CUA_TURN_CANCELLED", False, "cancelled"),
        ([hit], None, True, "extra"),
    ]:
        trace = Trace(1)
        with (
            patch("macos_qa.effects.ledger", return_value={"hits": hits}),
            patch("macos_qa.effects.now", side_effect=[0, 501 * MS]),
        ):
            assert not evaluate(trace, [0], {"success": code is None, "code": code}, moved)
        assert [r["event"] for r in trace.rows] == [reason]


def test_empty_or_deferred_presentation_does_not_change_app_time() -> None:
    trace = trial()
    trace.mark("cursor_publish", 8 * MS)
    group = summarize(trace.rows)["groups"][KEY]
    assert group["counts"]["unresolved_publish"] == 1
    trace.mark("lost", 19 * MS)
    group = summarize(trace.rows)["groups"][KEY]
    assert group["counts"]["lost"] == 1
    assert group["counts"]["unresolved_publish"] == 0
    assert group["metrics"]["first_effect"]["p50_ms"] == 9


def test_single_capture_barrier_includes_lock_wait_and_queues_may_repeat() -> None:
    trace = trial()
    for event, ns in [
        ("queue", 1),
        ("barrier_start", 2),
        ("barrier_end", 5),
        ("queue", 8),
        ("cursor_publish", 8),
        ("present", 9),
        ("pixel", 16),
    ]:
        trace.mark(event, ns * MS)
    metrics = summarize(trace.rows)["groups"][KEY]["metrics"]
    assert metrics["observe_to_queue"]["p50_ms"] == 0
    assert metrics["submit_to_queue"]["p50_ms"] == 0
    assert metrics["barrier"]["p50_ms"] == 3
    assert metrics["publish_to_present"]["p50_ms"] == 1
    assert metrics["publish_to_pixel"]["p50_ms"] == 8
    trace.mark("barrier_start", 3 * MS)
    trace.mark("barrier_end", 4 * MS)
    assert summarize(trace.rows)["outcomes"] == {"duplicate_stage": 1}


def test_ledger_polling_does_not_increment_product_retry_count() -> None:
    from macos_qa.effects import evaluate

    trace = Trace(1)
    hit = {"owner": True, "key": 0, "callback": 10, "ns": 11}
    with patch("macos_qa.effects.ledger", side_effect=[{"hits": []}, {"hits": [hit]}]):
        assert evaluate(trace, [0], {"success": True}, False)
    assert [r["event"] for r in trace.rows] == ["callback", "effect", "verify"]
