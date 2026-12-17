"""Real operator sessions against one synthetic window, in the disposable guest.

`live_operator_session` in the service crate runs the sessions with a scripted
planner and records what the daemon claimed. The window logs each press and
each input event itself. Only that log decides what reached the window.
"""

from __future__ import annotations

import json
import math
import subprocess
import time
from typing import Any

from .overlay import lines
from .probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    ROOT,
    bring_forward,
    fixture,
    probe,
    sample,
    stable_target,
    wait_for,
)

Row = dict[str, Any]
KEYS = ["North", "South", "East", "West"]
RUNS = 11
PAIRS = 28
ESCAPE, LETTER = 53, 0
MS = 1_000_000
QUIET = 1000 * MS
# Every record of the seven sessions, in order.
RECORDS = [
    *[("unmonitored", event) for event in ("armed", "unmonitored", "run", "end")],
    *[("runs", event) for event in ("armed", *["run"] * RUNS, "end")],
    *[("delays", event) for event in ("armed", *["run"] * 2 * PAIRS, "end")],
    *[("escape", event) for event in ("armed", "end", "escape")],
    *[("activity", event) for event in ("armed", "activity", "run", "end")],
    *[("dropped", event) for event in ("armed", "run", "read", "end")],
    *[("last", event) for event in ("armed", "run", "read", "end", "finish")],
]
ENDINGS = ["message", "message", "message", "escape", "transport", "dropped", "control"]
# Bounds from a replay of 28 recorded model runs. Not measurements.
MODELLED_MS = {
    "as_recorded": 1284,
    "planning_from_early_read": 1240,
    "also_first_step_before_the_whole_plan__not_in_this_build": 1161,
}


def judge(rows: list[Row], log: list[Row]) -> Row:
    """Match every claim with the window's own log, in both directions."""
    assert [(r["session"], r["event"]) for r in rows] == RECORDS, "missing or extra record"
    assert [r["how"] for r in rows if r["event"] == "end"] == ENDINGS
    window, *log = log
    assert window["event"] == "window"
    events = [[r for r in log if r["event"] == kind] for kind in ("press", "key", "held")]
    presses, keys, held = events
    assert sum(map(len, events)) == len(log), "input that nobody sent"

    check_presses(rows, presses, window["window"])
    (refusal,) = [r for r in rows if r["event"] == "unmonitored"]
    assert refusal["resumed"] - refusal["paused"] >= QUIET
    assert refusal["resumed"] < presses[0]["start"], "input without a monitor"
    check_escape(next(r for r in rows if r["event"] == "escape"), presses, keys, held)
    check_activity(next(r for r in rows if r["event"] == "activity"), presses, keys)
    return measure(rows, presses)


def check_presses(rows: list[Row], presses: list[Row], window: int) -> None:
    """Each claimed effect happened exactly once, and nothing else did."""
    claims: list[tuple[str, int, int]] = []
    armed = 0
    for row in rows:
        if row["event"] == "armed":
            armed = row["at"]
        elif row["event"] in ("run", "escape"):
            # Both the window's title and its log count every press.
            assert row["base"] == len(claims) and armed < row["sent"], row
        elif row["event"] == "read":
            assert row["base"] == len(claims), row
        if row["event"] == "run":
            at = [step["at"] for step in row["verified"]]
            assert len(at) == len(KEYS) and at[-1] <= row["done"], row
            claims += [(key, row["sent"], proof) for key, proof in zip(KEYS, at, strict=True)]
        elif row["event"] == "escape":
            # The third and fourth press of this plan must never happen.
            claims += [(key, row["sent"], row["posted"]) for key in KEYS[:2]]
    assert len(presses) == len(claims), "an effect is missing or happened twice"

    last = 0
    for count, (press, (key, sent, proven)) in enumerate(zip(presses, claims, strict=True), 1):
        assert (press["n"], press["key"], press["window"]) == (count, key, window), press
        assert max(last, sent) < press["start"] <= press["ns"] < proven, press
        last = press["ns"]


def check_escape(row: Row, presses: list[Row], keys: list[Row], held: list[Row]) -> None:
    """Escape came while the third press was being checked, and ended it."""
    assert len(held) == 1, "the window never held a check, or held two"
    hold = held[0]
    assert hold["released"], "the window went on before the session had stopped"
    assert hold["ns"] < row["posted"] < row["stopped"] < hold["until"], (row, hold)
    assert row["quiet"] - row["stopped"] >= QUIET
    late = [p for p in presses if row["posted"] <= p["ns"] and p["start"] <= row["quiet"]]
    assert not late, late
    received = [(k["code"], k["down"]) for k in keys if row["posted"] <= k["ns"] <= row["quiet"]]
    assert received == [(ESCAPE, True), (ESCAPE, False)], received


def check_activity(row: Row, presses: list[Row], keys: list[Row]) -> None:
    """The other key arrived once, and the window stayed untouched meanwhile."""
    assert row["posted"] < row["paused"] < row["resumed"]
    assert row["resumed"] - row["paused"] >= QUIET
    late = [p for p in presses if row["posted"] <= p["ns"] and p["start"] <= row["resumed"]]
    assert not late, late
    received = [(k["code"], k["down"]) for k in keys if row["posted"] <= k["ns"] <= row["resumed"]]
    assert received == [(LETTER, True), (LETTER, False)], received
    assert len(keys) == 4, keys


def percentiles(times: list[int]) -> Row:
    ordered = sorted(times)
    rank = {p: ordered[math.ceil(len(ordered) * p / 100) - 1] for p in (50, 95)}
    return {"n": len(ordered), "p50": rank[50] / MS, "p95": rank[95] / MS}


def measure(rows: list[Row], presses: list[Row]) -> Row:
    """Milliseconds of this build. No model planned anything here."""
    runs = [r for r in rows if (r["session"], r["event"]) == ("runs", "run")]
    times: dict[str, list[int]] = {}
    for run in runs:
        first, last = presses[run["base"]], presses[run["base"] + len(KEYS) - 1]
        marks = {
            "read_to_planning": run["planning"] - run["begun"],
            "read_to_ready": run["ready"] - run["begun"],
            "send_to_first_effect": first["ns"] - run["sent"],
            "first_to_last_effect": last["ns"] - first["ns"],
            "send_to_last_effect": last["ns"] - run["sent"],
            "read_to_last_effect": last["ns"] - run["begun"],
            "last_effect_to_proof": run["done"] - last["ns"],
            "planning_to_ready": run["ready"] - run["planning"],
        }
        assert all(value > 0 for value in marks.values()), marks
        for name, value in marks.items():
            times.setdefault(name, []).append(value)
    escape = next(r for r in rows if r["event"] == "escape")
    activity = next(r for r in rows if r["event"] == "activity")
    ends = [r for r in rows if r["event"] == "end"]
    assert all(r["closed"] <= r["unmonitored"] for r in ends)
    return {
        "model": "none, scripted planner",
        "observe_plan_act": overlap(rows),
        "first": {name: values[0] / MS for name, values in times.items()},
        "warm": {name: percentiles(values[1:]) for name, values in times.items()},
        "early_read_held": sum(r["early_read_holds"] for r in runs),
        "escape_to_stop": (escape["stopped"] - escape["posted"]) / MS,
        "activity_to_pause": (activity["paused"] - activity["posted"]) / MS,
        "closed_to_tap_removed": {
            r["session"]: (r["unmonitored"] - r["closed"]) / MS for r in ends
        },
    }


def overlap(rows: list[Row]) -> Row:
    """From the start of a read to the fourth proof, with recorded planning times."""
    runs = [r for r in rows if (r["session"], r["event"]) == ("delays", "run")]
    times: dict[bool, list[int]] = {True: [], False: []}
    for run in runs:
        planner = run["planner"]
        early = planner["overlap"] and run["early_read_holds"]
        assert planner["from"] == run["planning" if early else "ready"], run
        assert run["sent"] >= max(run["ready"], planner["from"] + planner["delay"] * MS), run
        times[planner["overlap"]].append(run["done"] - run["begun"])
    for first, second in zip(runs[::2], runs[1::2], strict=True):
        pair = first["planner"], second["planner"]
        assert pair[0]["delay"] == pair[1]["delay"] and pair[0]["overlap"] != pair[1]["overlap"]
    under = {mode: sum(t < 1000 * MS for t in values) for mode, values in times.items()}
    return {
        "measured_planning_from_early_read": {
            **percentiles(times[True]),
            "under_1000": under[True],
        },
        "measured_planning_from_ready": {**percentiles(times[False]), "under_1000": under[False]},
        "measured_saving": percentiles(
            [late - early for early, late in zip(times[True], times[False], strict=True)]
        ),
        "modelled_medians": MODELLED_MS,
    }


def processes() -> dict[int, str]:
    """Everything that came from this run's folder."""
    listed = subprocess.check_output(["ps", "-axo", "pid=,command="], text=True).splitlines()
    rows = [line.strip().split(maxsplit=1) for line in listed]
    ours = (str(ROOT), "sky-cua")
    return {int(pid): name for pid, name in rows if any(part in name for part in ours)}


def run_operator() -> None:
    # Let the fresh guest finish login before launching the synthetic app.
    time.sleep(10)
    # The sampler that this starts outlives the trial, so it counts as present before it.
    sample()
    before = processes()
    log, records = EVIDENCE / "Operator.log", EVIDENCE / "operator-rows.jsonl"
    with fixture("Operator", binary="Operator") as pid:
        bring_forward("Operator", pid)
        window = lines(log)[0]["window"]
        bounds = next(w["bounds"] for w in sample()["windows"] if w["id"] == window)
        x = bounds["X"] + bounds["Width"] / 2
        y = bounds["Y"] + bounds["Height"] / 2
        stable_target(pid, x, y)
        target = {
            "window": {"pid": pid, "window_id": str(window)},
            "control": str(CONTROL),
            "fixture": str(BUILD / "Operator"),
            "rows": str(records),
        }
        probe("operator_session", OPERATOR_TARGET=json.dumps(target))
        after = sample()
        assert after["front"] == pid and after["buttons"] == after["modifiers"] == 0
    wait_for(lambda: not processes().keys() - before.keys(), "a process is still running", 3)
    # The window has exited, so its log is complete.
    result = judge(lines(records), lines(log))
    result["bounds"] = bounds
    (EVIDENCE / "operator.json").write_text(json.dumps(result, indent=2))
    print("measured on this build", json.dumps(result), flush=True)
