"""Challenge the independent guest evaluator without any desktop access."""

import hashlib
import json
import random

import pytest

from macos_qa.sequence import (
    CASES,
    FAULTS,
    REPETITIONS,
    ROUTES,
    check_hits,
    check_order,
    check_receipt,
    expected,
    schedule,
    stopped_gates,
)


@pytest.mark.parametrize("app", CASES)
def test_sequence_effect_evaluator_rejects_wrong_owner_order_count_and_title(app: str) -> None:
    hits = [
        {"window": 1, "key": key, "title": title, "callback": i * 2 + 1, "ns": i * 2 + 2}
        for i, (key, title) in enumerate(zip(CASES[app], expected(app), strict=True))
    ]
    check_hits(app, 1, hits, 4)
    for wrong in [
        hits[:-1],
        [*hits, hits[-1]],
        hits[::-1],
        [*hits[:3], dict(hits[-1], window=2)],
        [*hits[:3], dict(hits[-1], title=expected(app)[0])],
    ]:
        with pytest.raises(AssertionError):
            check_hits(app, 1, wrong, 4)


@pytest.mark.parametrize("app", CASES)
def test_sequence_requires_accessible_and_document_order(app: str) -> None:
    order = list("1234") if app == "Keypad" else ["Dune", "Middlemarch", "Persuasion", "Beloved"]
    hits = [
        {"order": order[i:] + order[:i] if app == "Keypad" else order, "selected": [name]}
        for i, name in enumerate(CASES[app], 1)
    ]
    record = {"hits": hits, "order": order, "documentOrder": order}
    check_order(app, record)
    for key in ["order", "documentOrder"]:
        for wrong in [[], order[:-1], order[::-1]]:
            with pytest.raises(AssertionError):
                check_order(app, {**record, key: wrong})
    for wrong_hit in [dict(hits[0], order=[]), dict(hits[0], order=order[::-1])]:
        with pytest.raises(AssertionError):
            check_order(app, dict(record, hits=[wrong_hit, *hits[1:]]))
    if app == "Reading List":
        with pytest.raises(AssertionError):
            check_order(app, dict(record, hits=[dict(hits[0], selected=[]), *hits[1:]]))


def test_sequence_effect_evaluator_rejects_unverified_or_duplicate_evidence() -> None:
    effect = {"outcome": "verified", "possible_write": True, "revision": 1, "reads": 1}
    first = {"id": 1, "effect": effect}
    second = {"id": 2, "effect": dict(effect, revision=2)}
    receipt = {
        "verified": [first, second],
        "revision": 2,
        "skipped": [3, 4],
        "last_possible_write": 2,
        "stop": "refused",
    }
    frame = {"type": "mac_sequence", "receipt": receipt}
    check_receipt(frame, "refused", 2, 2)
    for change in [
        {"outcome": "unknown"},
        {"reads": 0},
        {"possible_write": False},
        {"revision": 1},
    ]:
        second["effect"] = dict(effect, revision=2) | change
        with pytest.raises(AssertionError):
            check_receipt(frame, "refused", 2, 2)


def test_sequence_gates_come_only_from_stops_in_order() -> None:
    log = """
 INFO sky_cua_service: listening gate="unrelated"
 INFO sky_cua_service::daemon::sequence: macOS sequence stopped gate="observation_lost" code="SnapshotStale"
 INFO sky_cua_service::daemon::sequence: macOS sequence stopped gate="owner"
"""
    assert stopped_gates(log) == ['gate="observation_lost"', 'gate="owner"']
    styled = 'macOS sequence stopped \x1b[3mgate\x1b[0m\x1b[2m=\x1b[0m"owner"'
    assert stopped_gates(styled) == ['gate="owner"']
    assert stopped_gates("") == []


@pytest.mark.parametrize(("kind", "count"), REPETITIONS.items())
def test_every_schedule_keeps_the_cold_set_and_all_fault_cases(kind: str, count: int) -> None:
    assert REPETITIONS == {"fast": 5, "benchmark": 100}, kind
    tasks = schedule(count, random.Random(177))
    for pair in range(count + 1):
        assert sorted(route for n, route in tasks if n == pair) == sorted(ROUTES)
    assert [route for n, route in tasks if n == 0] == ROUTES
    faults = [route for n, route in tasks if n < 0]
    assert faults == ["covered", *FAULTS, "sheet"]
    assert len(set(faults)) == 14
    assert tasks[-13:] == [(-1, case) for case in [*FAULTS, "sheet"]]


def test_benchmark_order_matches_earlier_release_evidence() -> None:
    rng = random.Random(177)
    tasks = [schedule(100, rng) for _ in CASES]
    digest = hashlib.sha256(json.dumps(tasks).encode()).hexdigest()
    assert digest == "f89d456220b4b1ed5e2597fdcc4cf797c30aa98c17d636cbabead111937f8717"
