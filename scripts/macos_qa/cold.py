"""First Accessibility read of Brave and Electron windows covered since creation."""

from __future__ import annotations

import itertools
import json
import plistlib
import re
import shutil
import subprocess
import time
from collections import Counter
from collections.abc import Iterator
from contextlib import contextmanager
from typing import Any

from live_desktop_smoke import appshot_action_fences
from macos_qa.delivery import Desktop, daemon, daemon_log, engine_app, save, window_state
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, Results, probe, process, sample, wait_for

Payload = dict[str, Any]
# Long enough for a woken renderer to publish its actions.
SETTLE = 2.4
# Outlasts the two seconds the daemon itself watches for a delayed raise.
WATCH = 2.5
# The cover samples every few milliseconds. A longer silence could hide a change.
MAX_GAP = 0.25
# macOS animates a new window for a moment after its page has loaded.
AT_REST = 0.5


def focus_cover(cover: int) -> None:
    # Only the cover receives this Accessibility request, never the browser.
    subprocess.run([BUILD / "Fixture", "front", str(cover), "ColdCover"], check=True, timeout=5)
    wait_for(lambda: sample()["front"] == cover, "cover not active")


@contextmanager
def cold_cover(engine: str) -> Iterator[int]:
    contents = CONTROL / "ColdCover.app/Contents"
    (contents / "MacOS").mkdir(parents=True, exist_ok=True)
    executable = contents / "MacOS/ColdCover"
    shutil.copy2(BUILD / "ColdCover", executable)
    (contents / "Info.plist").write_bytes(
        plistlib.dumps(
            {
                "CFBundleName": "ColdCover",
                "CFBundleExecutable": "ColdCover",
                "CFBundlePackageType": "APPL",
                "CFBundleIdentifier": "org.sky-cua.qa.ColdCover",
            }
        )
    )
    name = f"ColdCover-{engine}"
    with process(name, [str(executable)]) as pid:
        wait_for(lambda: any(w["pid"] == pid for w in sample()["windows"]), "cover did not appear")
        focus_cover(pid)
        yield pid


def cover_trace(engine: str) -> tuple[list[Payload], list[Payload]]:
    """Complete samples and any input the cover received."""
    log = (EVIDENCE / f"ColdCover-{engine}.log").read_text()
    events = [json.loads(line) for line in log[: log.rfind("\n")].splitlines() if line[:1] == "{"]
    return [e for e in events if "windows" in e], [e for e in events if "input" in e]


def rows(tick: Payload, *pids: int) -> list[Payload]:
    return [w for w in tick["windows"] if w["pid"] in pids]


def at_rest(trace: list[Payload], target: int) -> bool:
    """Whether every sample of the last AT_REST seconds shows the target's windows alike."""
    if not trace or trace[-1]["time"] - trace[0]["time"] < AT_REST:
        return False
    since = trace[-1]["time"] - AT_REST
    latest = rows(trace[-1], target)
    return bool(latest) and all(
        rows(tick, target) == latest for tick in trace if tick["time"] >= since
    )


def verify_covered(trace: list[Payload], cover: int, target: int) -> Payload:
    """Every sample since before the first target window keeps it under the cover."""
    first = next((i for i, tick in enumerate(trace) if rows(tick, target)), 0)
    assert first > 0, "the cover was not sampled before the first target window"
    (covering,) = rows(trace[first - 1], cover)
    outer = covering["bounds"]
    timeline: dict[str, int] = {}
    start = trace[first]["time"]
    for tick in trace[first - 1 :]:
        stack = rows(tick, cover, target)
        assert stack[0] == covering and covering["alpha"] == 1, f"exposed above the cover: {stack}"
        for window in stack[1:]:
            inner = window["bounds"]
            for axis, edge in (("X", "Width"), ("Y", "Height")):
                assert (
                    outer[axis] <= inner[axis]
                    and inner[axis] + inner[edge] <= outer[axis] + outer[edge]
                ), f"exposed outside the cover: {window}"
            for label, reached in (
                ("opaque_ms", window["alpha"] == 1),
                ("loaded_ms", "clicks=" in window["title"]),
                ("hidden_ms", window["title"].endswith("hidden")),
            ):
                if reached and window["title"].startswith("SkyTarget"):
                    timeline.setdefault(label, round((tick["time"] - start) * 1000))
    times = [tick["time"] for tick in trace[first - 1 :]]
    assert longest_gap(times) < MAX_GAP, "gap in the evidence"
    return {
        "samples": len(times),
        "first_window_gap_ms": round((times[1] - times[0]) * 1000),
        "longest_gap_ms": round(longest_gap(times) * 1000),
        "timeline": timeline,
    }


def longest_gap(times: list[float]) -> float:
    return max((b - a for a, b in itertools.pairwise(times)), default=0)


def verify_undisturbed(
    trace: list[Payload], cover: int, target: int, window: int, *, presses: int, until: float
) -> None:
    """Nothing but the target's own click count may change, and only once."""
    assert trace and trace[-1]["time"] >= until, "missing samples through settlement"
    assert longest_gap([tick["time"] for tick in trace]) < MAX_GAP, "gap in the evidence"

    def state(tick: Payload) -> tuple[Any, ...]:
        stack = [(w["id"], w["bounds"]) for w in rows(tick, cover, target)]
        return tick["active"], tick["pointer"], stack

    counts: dict[int, list[int]] = {}
    for tick in trace:
        assert tick["active"] and state(tick) == state(trace[0]), tick
        for row in rows(tick, target):
            match = re.search(r"clicks=(\d+)", row["title"])
            assert match is not None, row
            count = int(match[1])
            seen = counts.setdefault(row["id"], [])
            if seen[-1:] != [count]:
                seen.append(count)
    expected = {id_: list(range(presses + 1)) if id_ == window else [0] for id_ in counts}
    assert len(counts) == 2 and counts == expected, counts


def phases(pid: int) -> list[Payload]:
    """The daemon's own record of each walk and activation attempt."""
    return [
        {
            key: json.loads(value)
            for key, value in re.findall(r'(\w+)=("[^"]*"|\[[^\]]*\]|\w+)', line)
        }
        for line in daemon_log().splitlines()
        if "Chromium accessibility phase" in line and f"pid={pid} " in line
    ]


def page_button(shot: Payload) -> Payload | None:
    matches = [
        e
        for e in shot["elements"]
        if e["role"] == "button" and e.get("name") == "Increment fixture"
    ]
    assert len(matches) <= 1, matches
    return matches[0] if matches else None


def summary(shot: Payload, elapsed: float) -> Payload:
    button = page_button(shot)
    return {
        "elapsed_ms": round(elapsed * 1000),
        "elements": len(shot["elements"]),
        "actionable_roles": Counter(e["role"] for e in shot["elements"] if e["semantic_actions"]),
        "page_button_actions": button and button["semantic_actions"],
        "coverage": shot["coverage"],
        "codes": [d["code"] for d in shot["diagnostics"]],
    }


def verify_coverage(shot: Payload) -> str | None:
    """The gap an observation must admit, judged from the known page button."""
    button = page_button(shot)
    gap = None
    if button is None:
        gap = "AccessibilityWebContentMissing"
    elif "click" not in button["semantic_actions"]:
        gap = "AccessibilityWebActionsMissing"
    codes = {d["code"] for d in shot["diagnostics"] if d["code"].startswith("AccessibilityWeb")}
    assert codes == ({gap} if gap else set()), (button, codes)
    assert shot["coverage"]["semantics_complete"] == (gap is None), shot["coverage"]
    return gap


def cold_engine(report: Results, desktop: Desktop, engine: str) -> None:
    def loaded(titles: set[str]) -> bool:
        return all(
            any(t.startswith(f"{label} clicks=0 states=") for t in titles)
            for label in ("SkyTarget", "SkySibling")
        )

    result: Payload = {}
    with cold_cover(engine) as cover, engine_app(engine, "cold.html", loaded) as pid:
        try:
            focus_cover(cover)
            wait_for(lambda: at_rest(cover_trace(engine)[0], pid), "windows still opening")
            began = time.time()
            window = desktop.window(pid, "SkyTarget ")
            shot: Payload = {}
            gap = None
            for label in ("first", "fresh"):
                if label == "fresh":
                    time.sleep(SETTLE)
                title = window_state(sample(), window)["title"]
                done = len(phases(pid))
                started = time.monotonic()
                shot = desktop.observe(window)
                elapsed = time.monotonic() - started
                walks = phases(pid)[done:]
                result[label] = {"title": title, **summary(shot, elapsed), "phases": walks}
                gap = verify_coverage(shot)

            initial, *attempt = result["first"]["phases"]
            if initial["web_areas"] > initial["empty_web_areas"]:
                wake = "ALREADY ACTIVE"
            else:
                assert [a["phase"] for a in attempt] == ["activation", "reread"], attempt
                woke = attempt[1]["web_areas"] > attempt[1]["empty_web_areas"]
                wake = "WOKE" if woke else "NO PAGE CONTENT"
            report.record(f"cold_{engine}_wake", wake)

            presses = 0
            if gap is None:
                button = page_button(shot)
                assert button and button["bounds"]["width"] > 0 < button["bounds"]["height"], button
                presses = 1
                action = desktop.call(
                    "desktop_pointer",
                    operation="click",
                    **appshot_action_fences(shot),
                    element_index=button["element_index"],
                )
                result["press"] = action["message"]
                codes = {entry["code"] for entry in action["diagnostics"]}
                assert "Accessibility" in action["message"], action["message"]
                assert not codes & {"ProcessTargetedInputUnavailable", "WindowOrderChanged"}, codes
            until = time.time() + WATCH
            wait_for(lambda: cover_trace(engine)[0][-1]["time"] >= until, "settlement samples")
        finally:
            trace, received = cover_trace(engine)
            save(f"cold-{engine}", result)
        result["cover"] = verify_covered(trace, cover, pid)
        save(f"cold-{engine}", result)
        assert not received, f"the cover received input: {received}"
        during = [tick for tick in trace if tick["time"] >= began]
        verify_undisturbed(during, cover, pid, window, presses=presses, until=until)
        report.record(f"cold_{engine}_press", "BACKGROUND" if presses else f"NO INPUT {gap}")

        # Subscribe only after both ordinary cold reads and the independent effect trace.
        probe("engine_revisions", ENGINE_PID=str(pid), ENGINE_WINDOW=str(window))
        (EVIDENCE / "live_engine_revisions.log").rename(EVIDENCE / f"{engine}-revisions.log")


def run_cold(report: Results, missing: set[str]) -> None:
    for engine, runtime in (("chromium", "Chromium.tar"), ("electron", "Electron.zip")):
        blocked = ", ".join(sorted(missing)) or (
            "" if (BUILD / runtime).is_file() else f"missing {runtime}"
        )

        def check(engine: str = engine) -> None:
            with daemon() as desktop:
                cold_engine(report, desktop, engine)

        report.check(f"cold_{engine}", check, blocked)
