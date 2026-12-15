"""Version 1 effect timeline. Read an exported JSONL batch without loading any app data."""

import itertools
import json
import time
from bisect import bisect_right
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

Row = dict[str, Any]
EVENTS = {
    "attempt",
    "observe",
    "queue",
    "ax_start",
    "ax_end",
    "cache_hit",
    "capture_start",
    "frame",
    "encode_start",
    "encode_end",
    "copy_start",
    "copy_end",
    "ipc",
    "planner_send",
    "first_output",
    "command",
    "writer",
    "validation",
    "final_validation",
    "dispatch",
    "post",
    "callback",
    "effect",
    "verify",
    "response",
    "cursor_publish",
    "cursor_receive",
    "cursor_draw",
    "present",
    "pixel",
    "timeout",
    "lost",
    "barrier_start",
    "barrier_end",
    "stop",
    "release",
    "cue",
    "submit",
    "returned",
    "observed",
    "stall",
    "resume",
    "finish",
    "refusal",
    "indeterminate",
    "cancelled",
    "wrong_target",
    "late",
    "retry",
    "skipped",
    "extra",
    "false_success",
    "moved",
    "error",
}
RENDER = {"cursor_publish", "cursor_receive", "cursor_draw", "present", "pixel", "lost"}
ONCE = {
    "writer",
    "validation",
    "final_validation",
    "dispatch",
    "capture_start",
    "frame",
    "encode_start",
    "encode_end",
    "copy_start",
    "copy_end",
    "barrier_start",
    "barrier_end",
}
STAGES = ONCE | {"queue", "ax_start", "ax_end"}
LABELS = {
    "clock": {"guest", "host", "provider"},
    "event": EVENTS,
    "mode": {"visible", "hidden", "stalled", "unavailable"},
    "case": {"keypad", "navigate", "moved", "covered"},
    "strategy": {"single", "plan", "local", "compact"},
    "client": {"mcp", "js"},
    "temperature": {"cold", "warm"},
    "stages": {"on", "off"},
    "planner": {"none", "simulated", "measured"},
}
REQUIRED = {"v", "clock", "run", "call", "obs", "step", "event", "ns"}


def validate(row: Row) -> Row:
    if not row.keys() >= REQUIRED or row.get("v") != 1:
        raise ValueError("invalid effect trace header")
    for key, value in row.items():
        if key in LABELS:
            if not isinstance(value, str) or value not in LABELS[key]:
                raise ValueError("invalid trace category")
        elif (
            key not in REQUIRED | {"bytes", "count", "pair", "block"}
            or type(value) is not int
            or not 0 <= value < 2**64
        ):
            raise ValueError("invalid trace field")
    return row


def now() -> int:
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC)


class Trace:
    def __init__(self, run: int, enabled: bool = True):
        self.run = run
        self.step = 0
        self.rows: list[Row] = []
        self.enabled = enabled

    def mark(
        self, event: str, ns: int | None = None, *, step: int | None = None, **fields: Any
    ) -> None:
        if self.enabled:
            step = self.step if step is None else step
            self.rows.append(
                dict(
                    v=1,
                    clock="guest",
                    run=self.run,
                    step=step,
                    call=step,
                    obs=step,
                    event=event,
                    ns=now() if ns is None else ns,
                    **fields,
                )
            )

    def export(self, path: Path) -> None:
        lines = [json.dumps(validate(row), separators=(",", ":")) for row in self.rows]
        with path.open("a") as out:
            out.write("".join(line + "\n" for line in lines))


def join_markers(trials: list[Trace], samples: list[Row]) -> Trace:
    """One file per daemon lifetime. Only the synchronous stages use time brackets."""
    joined = Trace(0)
    windows = []
    for trial in trials:
        start = None
        for row in trial.rows:
            if row["event"] in ("observe", "submit"):
                start = row
            elif row["event"] in ("observed", "returned") and start:
                windows.append((start["ns"], row["ns"], trial, start["step"]))
                start = None
    starts = [w[0] for w in windows]
    if any(a[1] >= b[0] for a, b in itertools.pairwise(windows)):
        raise ValueError("ambiguous request windows")
    calls: dict[int, tuple[Trace, int]] = {}
    for marker in samples:
        validate(marker)
        if marker["clock"] != "guest":
            raise ValueError("foreign clock in daemon trace")
        if marker["event"] in RENDER:
            continue
        i = bisect_right(starts, marker["ns"]) - 1
        if i < 0 or windows[i][1] < marker["ns"]:
            continue  # setup, doctor or teardown
        _, _, trial, step = windows[i]
        if marker["event"] == "dispatch" and marker["call"]:
            if marker["call"] in calls:
                raise ValueError("ambiguous dispatch ID")
            calls[marker["call"]] = (trial, step)
        joined.rows.append(dict(marker, run=trial.run, step=step, call=step, obs=step))
    for marker in samples:
        if marker["event"] in RENDER:
            if marker["call"] not in calls:
                raise ValueError("unmatched cursor event")
            trial, step = calls[marker["call"]]
            joined.rows.append(dict(marker, run=trial.run, step=step, call=step, obs=step))
    return joined


def outcome(rows: list[Row]) -> str:
    """Only score complete, serial, independently witnessed runs."""
    events = Counter(r["event"] for r in rows if r["clock"] == "guest")
    for reason in (
        "wrong_target",
        "extra",
        "indeterminate",
        "cancelled",
        "false_success",
        "late",
        "error",
    ):
        if events[reason]:
            return reason
    if any(events[e] != 1 for e in ("attempt", "response", "finish")):
        return "incomplete"
    if events["refusal"]:
        if rows[0]["case"] == "moved" and (
            events["moved"] != 1 or events["effect"] or events["callback"]
        ):
            return "invalid_control"
        return "refusal"
    if events["skipped"]:
        return "skipped"
    if events["moved"] or rows[0]["case"] == "moved":
        return "stale"
    count = {"keypad": 4, "navigate": 2, "covered": 1, "moved": 1}[rows[0]["case"]]
    if events["effect"] > count:
        return "extra"
    if not events["effect"]:
        return "false_success"
    if events["effect"] != count:
        return "incomplete"
    if rows[0]["case"] == "navigate" and events["cue"] != 1:
        return "incomplete"
    if rows[0]["mode"] == "stalled" and (events["stall"] != 1 or events["resume"] != 1):
        return "incomplete"
    if events["command"] != (count if rows[0]["strategy"] == "single" else 1):
        return "incomplete"
    last = 0
    for step in range(1, count + 1):
        local = [r for r in rows if r["step"] == step and r["clock"] == "guest"]
        if len({(r["obs"], r["call"]) for r in local}) > 1:
            return "uncorrelated"
        times = {r["event"]: r["ns"] for r in local}
        for event in ("observe", "observed", "submit", "returned", "callback", "effect", "verify"):
            if event not in times or events[event] != count:
                return "incomplete"
        stage_counts = Counter(r["event"] for r in local)
        if any(stage_counts[name] > 1 for name in ONCE):
            return "duplicate_stage"
        if rows[0].get("stages") == "on" and not times.keys() >= STAGES:
            return "incomplete"
        if (step == 1 or rows[0]["strategy"] == "single") and not times["observed"] <= times.get(
            "command", -1
        ) <= times["submit"]:
            return "invalid_order"
        if not (
            last
            <= times["observe"]
            <= times["observed"]
            <= times["submit"]
            <= times["callback"]
            <= times["effect"]
            <= times["verify"]
            and times["submit"] <= times["returned"] <= times["verify"]
        ):
            return "invalid_order"
        if (
            "final_validation" in times
            and not times.get("dispatch", 2**64) <= times["final_validation"] <= times["callback"]
        ):
            return "invalid_order"
        if "dispatch" in times and not times["submit"] <= times["dispatch"] <= times["callback"]:
            return "invalid_order"
        if (
            step == 1
            and rows[0]["case"] == "navigate"
            and not times["effect"] <= times.get("cue", -1) <= times["verify"]
        ):
            return "invalid_order"
        if (
            step == 1
            and rows[0]["mode"] == "stalled"
            and not times.get("stall", 2**64) <= times["submit"] < times.get("resume", -1)
        ):
            return "invalid_control"
        last = times["verify"]
    ends = {r["event"]: r["ns"] for r in rows if r["clock"] == "guest"}
    if not last <= ends.get("response", -1) <= ends.get("finish", -1):
        return "late"
    return "success"


def statistics(values: list[int], warm: bool) -> Row:
    ordered = sorted(values)
    n = len(values)
    return {
        "n": n,
        "exploratory": not warm or n < 100,
        "p50_ms": ordered[(n - 1) // 2] / 1e6,
        "p95_ms": ordered[(95 * n - 1) // 100] / 1e6,
    }


def measures(rows: list[Row]) -> dict[str, list[int]]:
    samples: dict[str, list[int]] = defaultdict(list)
    guest = [r for r in rows if r["clock"] == "guest"]
    timeline: dict[str, list[int]] = defaultdict(list)
    calls: dict[tuple[str, int, int], dict[str, int]] = defaultdict(dict)
    for row in sorted(rows, key=lambda r: r["ns"]):
        clock = row["clock"]
        stages = calls[clock, row["call"], row["step"]]
        stages[row["event"]] = row["ns"]
        if row["event"] == "queue" and clock == "guest":
            for start_event, end_event in (("observe", "observed"), ("submit", "returned")):
                if start_event in stages and end_event not in stages:
                    stages.setdefault(start_event + "_admission", row["ns"])
        if row["event"] == "ax_end" and "ax_start" in stages:
            samples["ax" if clock == "guest" else f"{clock}_ax"].append(
                row["ns"] - stages.pop("ax_start")
            )
    for row in guest:
        timeline[row["event"]].append(row["ns"])
    start = min(timeline["observe"])
    samples["first_effect"].append(min(timeline["effect"]) - start)
    samples["verified"].append(max(timeline["verify"]) - start)
    samples["first_submit_to_effect"].append(min(timeline["effect"]) - min(timeline["submit"]))
    if timeline["cue"]:
        samples["cue_to_effect"].append(max(timeline["effect"]) - min(timeline["cue"]))

    for (clock, _, _), times in calls.items():
        for a, b, name in [
            ("submit", "effect", "submit_to_effect"),
            ("submit", "returned", "request"),
            ("submit", "dispatch", "submit_to_dispatch"),
            ("writer", "validation", "validation"),
            ("validation", "dispatch", "validated_to_dispatch"),
            ("post", "callback", "post_to_callback"),
            ("dispatch", "effect", "dispatch_to_effect"),
            ("dispatch", "final_validation", "backend_validation"),
            ("cursor_publish", "cursor_receive", "publish_to_receive"),
            ("cursor_receive", "cursor_draw", "receive_to_draw"),
            ("cursor_draw", "present", "draw_to_present"),
            ("cursor_publish", "present", "publish_to_present"),
            ("cursor_publish", "pixel", "publish_to_pixel"),
            ("observe", "observe_admission", "observe_to_queue"),
            ("submit", "submit_admission", "submit_to_queue"),
            ("observe", "observed", "observation"),
            ("capture_start", "frame", "capture"),
            ("encode_start", "encode_end", "encode"),
            ("copy_start", "copy_end", "copy"),
            ("barrier_start", "barrier_end", "barrier"),
            ("planner_send", "first_output", "first_output"),
            ("planner_send", "command", "planner"),
            ("stall", "resume", "stall"),
        ]:
            if a in times and b in times and times[b] >= times[a]:
                samples[name if clock == "guest" else f"{clock}_{name}"].append(times[b] - times[a])
    return samples


Pair = tuple[int, int]
Pairs = dict[Pair, dict[str, list[int]]]


def deltas(after: Pairs, before: Pairs, warm: bool) -> Row:
    matched = after.keys() & before.keys()
    return {
        name: statistics([after[p][name][0] - before[p][name][0] for p in matched], warm)
        for name in ("first_effect", "verified", "first_submit_to_effect")
        if matched
    }


def summarize(rows: list[Row], *, matched: dict[str, Pairs] | None = None) -> Row:
    runs: dict[int, list[Row]] = defaultdict(list)
    for row in rows:
        runs[validate(row)["run"]].append(row)
    if not runs:
        raise ValueError("empty batch")
    groups: dict[str, Row] = {}
    successes: dict[str, Pairs] = {} if matched is None else matched
    seen: set[tuple[str, Pair]] = set()
    releases: dict[str, list[int]] = defaultdict(list)
    counts = Counter()
    for trial in runs.values():
        headers = [r for r in trial if r["event"] == "attempt"]
        if (
            len(headers) != 1
            or not {"pair", "case", "client", "strategy", "temperature", "mode", "planner"}
            <= headers[0].keys()
        ):
            raise ValueError("expected one complete attempt header per run")
        header = headers[0]
        trial.sort(key=lambda r: r["event"] != "attempt")
        key = "/".join(
            header[k] for k in ("client", "case", "strategy", "temperature", "planner", "mode")
        )
        group = groups.setdefault(
            key,
            {
                "attempts": 0,
                "successes": 0,
                "failures": Counter(),
                "counts": Counter(),
                "metrics": {},
            },
        )
        group["attempts"] += 1
        for row in trial:
            group["counts"][row["event"]] += row.get("count", 1)
            if "bytes" in row:
                group["counts"][row["event"] + "_bytes"] += row["bytes"]
        pair = (header.get("block", 0), header["pair"])
        if (key, pair) in seen:
            raise ValueError("duplicate comparison pair")
        seen.add((key, pair))
        guest = [r for r in trial if r["clock"] == "guest"]
        for pub in (r for r in guest if r["event"] == "cursor_publish"):
            if not any(
                r["step"] == pub["step"] and r["event"] in {"lost", "present"} for r in guest
            ):
                group["counts"]["unresolved_publish"] += 1
        stops = [r["ns"] for r in guest if r["event"] == "stop"]
        released = [r["ns"] for r in guest if r["event"] == "release"]
        if stops and released and max(released) >= min(stops):
            releases[key].append(max(released) - min(stops))
        reason = outcome(trial)
        counts[reason] += 1
        if reason != "success":
            group["failures"][reason] += 1
            continue
        group["successes"] += 1
        successes.setdefault(key, {})[pair] = measures(trial)
        if header["mode"] == "stalled":
            first = min(r["ns"] for r in guest if r["event"] == "effect")
            resume = next(r["ns"] for r in guest if r["event"] == "resume")
            group["counts"]["effect_during_stall"] += int(first < resume)
    for key, times in releases.items():
        groups[key]["metrics"]["stop_to_release"] = statistics(times, "/warm/" in key)
    for key, pairs in successes.items():
        group = groups[key]
        for metric in sorted({m for values in pairs.values() for m in values}):
            values = [v for samples in pairs.values() for v in samples.get(metric, [])]
            group["metrics"][metric] = statistics(values, "/warm/" in key and len(pairs) >= 100)
        control = key.rsplit("/", 1)[0] + "/hidden"
        if key != control and control in successes:
            group["minus_hidden"] = deltas(pairs, successes[control], "/warm/" in key)
    return {"attempts": len(runs), "outcomes": counts, "groups": groups}


BASELINE = "b1971482644f22596ed9c18177a67cfe46b7b14235787f3e90814e5b1984db37"


def read(path: Path) -> list[Row]:
    return [json.loads(line) for line in path.read_text().splitlines()]


def report(path: Path) -> Row:
    return summarize(read(path))


def compare(before: list[Path], after: list[Path]) -> Row:
    """Compare fresh interleaved blocks. Never silently substitute a new baseline."""
    settings = json.loads(before[0].with_name("conditions.json").read_bytes())
    if (
        settings.get("protocol") != 1
        or "thermal" not in settings
        or settings["thermal"] != settings.get("thermal_end")
    ):
        raise ValueError("use fresh protocol 1 blocks under stable thermal conditions")

    def cohort(paths: list[Path], expected: str | None) -> tuple[Row, dict[str, Pairs]]:
        rows: list[Row] = []
        matches: dict[str, Pairs] = {}
        for path in paths:
            digest = json.loads(path.with_name("archive.json").read_bytes())["sha256"]
            if expected is None:
                expected = digest
            if expected != digest:
                raise ValueError("unexpected archive")
            if json.loads(path.with_name("conditions.json").read_bytes()) != settings:
                raise ValueError("conditions differ")
            # Each guest file starts a new opaque run namespace.
            ids: dict[int, int] = {}
            for row in read(path):
                row["run"] = ids.setdefault(validate(row)["run"], len(rows) + 1)
                rows.append(row)
        summary = summarize(rows, matched=matches)
        summary["sha256"] = expected
        return summary, matches

    old, controls = cohort(before, BASELINE)
    new, candidates = cohort(after, None)
    if new["sha256"] == BASELINE:
        raise ValueError("candidate is baseline")
    return {
        "baseline": old,
        "candidate": new,
        "candidate_minus_baseline": {
            key: deltas(candidates[key], controls[key], "/warm/" in key)
            for key in candidates.keys() & controls.keys()
        },
    }


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("events", type=Path, nargs="+")
    parser.add_argument("--candidate", type=Path, nargs="+")
    args = parser.parse_args()
    if not args.candidate and len(args.events) != 1:
        parser.error("supply one events file or compare two cohorts with --candidate")
    result = compare(args.events, args.candidate) if args.candidate else report(args.events[0])
    print(json.dumps(result, sort_keys=True, indent=2))
