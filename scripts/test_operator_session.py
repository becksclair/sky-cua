"""Challenge the guest evaluator of the operator sessions without a desktop."""

from collections.abc import Callable
from copy import deepcopy
from typing import Any

import pytest

from macos_qa.operator_session import (
    ENDINGS,
    ESCAPE,
    KEYS,
    LETTER,
    MS,
    RECORDS,
    judge,
)

Row = dict[str, Any]
Trial = tuple[list[Row], list[Row]]


def trial() -> Trial:
    """What a correct build leaves behind, with one event per millisecond."""
    clock, endings = iter(range(MS, 20_000 * MS, MS)), iter(ENDINGS)
    rows: list[Row] = []
    log: list[Row] = [{"event": "window", "window": 7}]

    def press(key: str) -> None:
        count = sum(row["event"] == "press" for row in log) + 1
        row = {"event": "press", "n": count, "key": key, "window": 7}
        log.append({**row, "start": next(clock), "ns": next(clock)})

    def quiet() -> int:
        return [next(clock) for _ in range(1001)][-1]

    def key(code: int) -> None:
        for down in (True, False):
            log.append({"event": "key", "code": code, "down": down, "ns": next(clock)})

    for session, event in RECORDS:
        row: Row = {"session": session, "event": event}
        base = sum(row["event"] == "press" for row in log)
        if event == "run":
            row |= {k: next(clock) for k in ("begun", "planning", "ready")}
            if session == "delays":
                # Both runs of a pair come in either order.
                nth = sum(r["session"] == "delays" and r["event"] == "run" for r in rows)
                early = nth % 4 in (0, 3)
                start = row["planning" if early else "ready"]
                row["planner"] = {"delay": 100, "overlap": early, "from": start}
                while next(clock) < start + 100 * MS:
                    pass
            row["sent"] = next(clock)
            row |= {"base": base, "early_read_holds": True, "verified": []}
            for name in KEYS:
                press(name)
                row["verified"].append({"at": next(clock)})
            row["done"] = next(clock)
        elif event == "escape":
            row |= {"base": base, "sent": next(clock)}
            press(KEYS[0])
            press(KEYS[1])
            held = next(clock)
            row |= {k: next(clock) for k in ("posted", "stopped")}
            log.append({"event": "held", "ns": held, "until": next(clock), "released": True})
            key(ESCAPE)
            row["quiet"] = quiet()
        elif event == "armed":
            row["at"] = next(clock)
        elif event == "read":
            row["base"] = base
        elif event == "unmonitored":
            row["paused"] = next(clock)
            row["resumed"] = quiet()
        elif event == "activity":
            row |= {"posted": next(clock), "paused": next(clock)}
            key(LETTER)
            row["resumed"] = quiet()
        elif event == "end":
            how = {"how": next(endings)}
            row |= {**how, "closed": next(clock), "unmonitored": next(clock)}
        rows.append(row)
    return rows, log


def test_a_correct_trial_is_measured_without_its_first_run() -> None:
    result = judge(*trial())
    assert result["warm"]["first_to_last_effect"] == {"n": 10, "p50": 9.0, "p95": 9.0}
    assert result["warm"]["send_to_last_effect"]["p50"] == 11.0
    assert result["early_read_held"] == 11
    measured = result["observe_plan_act"]
    assert measured["measured_planning_from_early_read"] == {
        "n": 28,
        "p50": 115.0,
        "p95": 115.0,
        "under_1000": 28,
    }
    assert measured["measured_saving"]["p50"] == 1.0
    assert result["escape_to_stop"] == result["activity_to_pause"] == 1.0


def find(rows: list[Row], event: str, nth: int = 0) -> Row:
    return [row for row in rows if row["event"] == event][nth]


def again(rows: list[Row], event: str, nth: int, **changes: Any) -> None:
    rows.append({**find(rows, event, nth), **changes})


def drop(rows: list[Row], event: str, nth: int = 0) -> None:
    rows.remove(find(rows, event, nth))


def late_press(rows: list[Row], log: list[Row], event: str, after: str) -> None:
    """A press that should never have happened, right after the interruption."""
    at = find(rows, event)[after] + 1
    log.append({"event": "press", "n": 287, "key": "East", "window": 7, "start": at, "ns": at + 1})


FAULTS: dict[str, Callable[[list[Row], list[Row]], object]] = {
    "effect missing": lambda _, log: drop(log, "press", 5),
    "last effect missing": lambda _, log: drop(log, "press", -1),
    "effect twice": lambda _, log: again(log, "press", -1),
    "effect twice and counted": lambda _, log: again(log, "press", -1, n=287),
    "wrong button": lambda _, log: find(log, "press", 2).update(key="West"),
    "wrong window": lambda _, log: find(log, "press", 2).update(window=8),
    "effect before its command": lambda _, log: find(log, "press", 4).update(start=1),
    "effect after its proof": lambda rows, log: find(log, "press", 3).update(
        ns=find(rows, "run")["done"]
    ),
    "proof missing": lambda rows, _: find(rows, "run")["verified"].pop(),
    "run missing": lambda rows, _: drop(rows, "run"),
    "test cut short": lambda rows, _: drop(rows, "finish"),
    "session not ended": lambda rows, _: drop(rows, "end", -1),
    "wrong ending": lambda rows, _: find(rows, "end").update(how="control"),
    "press after Escape": lambda rows, log: late_press(rows, log, "escape", "stopped"),
    "press while paused": lambda rows, log: late_press(rows, log, "activity", "paused"),
    "press before the monitor": lambda rows, log: find(log, "press").update(
        start=find(rows, "unmonitored")["paused"] + 1
    ),
    "command before the monitor": lambda rows, _: find(rows, "armed", 2).update(
        at=find(rows, "run", 12)["sent"] + 1
    ),
    "title does not show the effects": lambda rows, _: find(rows, "read").update(base=281),
    "planner did not wait": lambda rows, _: find(rows, "run", 12)["planner"].update(delay=200),
    "pair planned the same way": lambda rows, _: find(rows, "run", 12)["planner"].update(
        overlap=False
    ),
    "hold timed out": lambda _, log: find(log, "held").update(released=False),
    "never held": lambda _, log: drop(log, "held"),
    "stopped only after the hold": lambda rows, log: find(log, "held").update(
        until=find(rows, "escape")["posted"]
    ),
    "Escape never arrived": lambda _, log: drop(log, "key"),
    "Escape arrived twice": lambda _, log: again(log, "key", 0),
    "other key never arrived": lambda _, log: drop(log, "key", 2),
    "someone else typed": lambda rows, log: again(log, "key", 0, ns=find(rows, "run")["sent"]),
    "someone else clicked": lambda _, log: log.append({"event": "other", "ns": 1}),
    "no quiet time after Escape": lambda rows, _: find(rows, "escape").update(
        quiet=find(rows, "escape")["stopped"] + 1
    ),
    "no quiet time while paused": lambda rows, _: find(rows, "activity").update(
        paused=find(rows, "activity")["resumed"] - 1
    ),
    "monitor gone before the close": lambda rows, _: find(rows, "end").update(unmonitored=0),
}


@pytest.mark.parametrize("fault", FAULTS)
def test_a_missing_or_uncertain_event_fails_the_trial(fault: str) -> None:
    rows, log = deepcopy(trial())
    FAULTS[fault](rows, log)
    with pytest.raises(AssertionError):
        judge(rows, log)
