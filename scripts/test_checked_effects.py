"""Mutation tests for the independent installed effect ledger."""

from macos_qa.checked_effects import correct


def test_checked_effect_needs_one_matching_publication_before_recognition() -> None:
    verified = {
        "mode": "delayed",
        "start_ns": 10,
        "effect_ns": 20,
        "recognition_ns": 21,
        "returned_ns": 21,
        "verified": True,
        "ack": True,
        "hits": 1,
        "callbacks": 1,
        "wrong": 0,
    }
    assert correct(verified)
    for mutation in (
        {"effect_ns": 9},
        {"effect_ns": 22},
        {"callbacks": 2},
        {"hits": 0},
        {"wrong": 1},
        {"verified": False},
    ):
        assert not correct(verified | mutation)
    late = verified | {
        "mode": "late",
        "code": "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
        "ack": False,
        "verified": False,
        "effect_ns": 22,
    }
    assert correct(late)
    assert not correct(late | {"ack": True})
    assert not correct(late | {"callbacks": 2})
    assert not correct(late | {"effect_ns": 20})
    refused = late | {
        "mode": "getter-move",
        "code": "SnapshotStale",
        "diverted": True,
        "hits": 0,
        "callbacks": 0,
    }
    assert correct(refused)
    assert not correct(refused | {"diverted": False})
    assert not correct(refused | {"callbacks": 1})
