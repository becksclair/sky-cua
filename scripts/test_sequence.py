"""Challenge the independent guest evaluator without any desktop access."""

import pytest

from macos_qa.sequence import CASES, check_hits, check_receipt, expected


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
