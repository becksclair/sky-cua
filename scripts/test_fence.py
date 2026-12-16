"""Challenge the guest evaluator of the AppShot fence without a desktop."""

import pytest

from macos_qa.fence import check_moves


def test_each_moving_appshot_is_matched_with_its_own_move() -> None:
    ledger = [{"event": "move", "x": x} for x in (204, 228, 252)]
    rows = [{"phase": "steady", "x": 180}, *({"phase": "move", "x": x} for x in (204, 228))]
    check_moves(rows, ledger)
    check_moves([*rows[:2], {"phase": "move", "code": "SnapshotStale"}], ledger)
    for wrong in [
        rows[:2],
        [*rows, {"phase": "move", "x": 252}],
        [*rows[:2], {"phase": "move", "x": 204}],
    ]:
        with pytest.raises((AssertionError, ValueError)):
            check_moves(wrong, ledger)
