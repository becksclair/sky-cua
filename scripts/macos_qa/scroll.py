"""Background scroll checks against synthetic AppKit, Chromium and Electron windows.

Window titles report each region's position: the first visible line of a
native text view, or a scroll offset. A separate process samples the window
server, so the daemon's own report is never the evidence of movement.
"""

from __future__ import annotations

import json
import plistlib
import re
import shutil
import subprocess
import time
from collections.abc import Iterator
from contextlib import contextmanager
from typing import Any

from live_desktop_smoke import appshot_action_fences
from macos_qa.delivery import Desktop, daemon, engine_app, save, verify_trace, window_state
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    Results,
    bring_forward,
    fixture,
    process,
    sample,
    wait_for,
)

Payload = dict[str, Any]


@contextmanager
def scroll_app() -> Iterator[int]:
    contents = CONTROL / "Scroll.app/Contents"
    (contents / "MacOS").mkdir(parents=True, exist_ok=True)
    shutil.copy2(BUILD / "ScrollFixture", contents / "MacOS/Scroll")
    (contents / "Info.plist").write_bytes(
        plistlib.dumps(
            {
                "CFBundleName": "Scroll",
                "CFBundleExecutable": "Scroll",
                "CFBundlePackageType": "APPL",
                "CFBundleIdentifier": "org.sky-cua.qa.Scroll",
            }
        )
    )
    with process("Scroll", [str(contents / "MacOS/Scroll"), "Scroll"]) as pid:
        wait_for(
            lambda: sum(w["pid"] == pid and w["layer"] == 0 for w in sample()["windows"]) == 2,
            "scroll fixture windows did not appear",
        )
        yield pid


def positions(title: str) -> dict[str, int]:
    return {key: int(value) for key, value in re.findall(r"(\w+)=(\d+)", title)}


def stack(state: Payload, pids: set[int]) -> list[int]:
    return [w["id"] for w in state["windows"] if w["pid"] in pids and w["layer"] == 0]


def element(shot: Payload, name: str) -> Payload:
    matches = [e for e in shot["elements"] if e.get("name") == name]
    assert len(matches) == 1, f"Expected one element named {name}, saw {len(matches)}"
    return matches[0]


class Scene:
    """A target window and its same-process sibling behind a full cover."""

    def __init__(self, desktop: Desktop, pid: int, cover: int, target: str, sibling: str):
        self.desktop = desktop
        self.pid = pid
        self.cover = cover
        self.window = desktop.window(pid, target)
        self.sibling = desktop.window(pid, sibling)

    def title(self, state: Payload | None = None) -> str:
        return window_state(state or sample(), self.window)["title"]

    def scroll(
        self,
        label: str,
        name: str,
        direction: str,
        moves: set[str],
        *,
        pages: int = 3,
        boundary: bool = False,
        covered: bool = False,
    ) -> str:
        shot = self.desktop.observe(self.window)
        target = element(shot, name)
        before = sample()
        save(label + "-before", before)
        pids = {self.pid, self.cover}
        order = stack(before, pids)
        assert before["front"] == self.cover and order[0] != self.window, order
        previous = positions(self.title(before))
        sibling_before = window_state(before, self.sibling)

        start = time.time()
        result = self.desktop.call(
            "desktop_scroll",
            **appshot_action_fences(shot),
            element_index=target["element_index"],
            direction=direction,
            pages=pages,
        )
        returned = time.time()
        # A title can be published after the action returns. Observe until it
        # changes, never repeat the action.
        deadline = time.monotonic() + (0.6 if boundary else 3)
        while time.monotonic() < deadline and self.title() == self.title(before):
            time.sleep(0.08)
        settling = time.time()
        time.sleep(0.4)
        after = sample()
        save(label + "-after", after)
        save(label + "-result", result)

        codes = [d["code"] for d in result["diagnostics"]]
        expected = "ScrollBoundaryReached" if boundary else "AccessibilityScroll"
        assert codes == [expected], (codes, result["message"])
        # The sibling, the cover, the stacking and the user's pointer stay.
        assert window_state(after, self.sibling) == sibling_before
        covers = [
            [w for w in state["windows"] if w["pid"] == self.cover] for state in (before, after)
        ]
        assert covers[0] == covers[1], covers
        assert '"wheel"' not in (EVIDENCE / "Cover.log").read_text(), "the cover received a wheel"
        assert after["front"] == self.cover and stack(after, pids) == order
        assert after["pointer"] == before["pointer"]
        trace = [
            json.loads(line)
            for line in (EVIDENCE / "Cover.log").read_text().splitlines()
            if '"order"' in line
        ]
        # A boundary returns between two samples, so the last sample before
        # the call opens the window the samples must cover.
        opening = [tick for tick in trace if tick["time"] < start][-1:]
        during = opening + [tick for tick in trace if tick["time"] >= start]
        save(label + "-during", during)
        verify_trace(during, order, before["pointer"], returned=returned, settling=settling)

        title = self.title(after)
        if covered and title == self.title(before):
            # A covered page may defer the scroll event that updates its
            # title. Uncover a strip and only read it; never repeat the scroll.
            bring_forward("Cover", self.cover, "partial")
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline and self.title() == title:
                time.sleep(0.08)
            uncovered = sample()
            save(label + "-uncovered", uncovered)
            assert uncovered["front"] == self.cover
            title = self.title(uncovered)
        current = positions(title)
        changed = {key for key in previous if current[key] != previous[key]}
        assert changed == moves, (previous, current)
        for key in moves:
            assert (current[key] > previous[key]) == (direction == "down"), (previous, current)
        return f"{previous} -> {current}"


def native_checks(report: Results, desktop: Desktop) -> None:
    with scroll_app() as pid, fixture("Cover", "partial", str(pid)) as cover:
        bring_forward("Cover", cover, "full")
        scene = Scene(desktop, pid, cover, "ScrollTarget", "ScrollSibling")
        reproduce_wheel(report, scene)
        for label, name, direction, moves, boundary in (
            ("native-doc-top", "Doc", "up", set(), True),
            ("native-inner-top", "Inner", "up", set(), True),
            ("native-doc", "Doc", "down", {"doc"}, False),
            ("native-inner", "Inner", "down", {"inner"}, False),
            ("native-outer", "Outer row 01", "down", {"outer"}, False),
        ):
            moved = scene.scroll(label, name, direction, moves, boundary=boundary)
            report.record(label, f"{'BOUNDARY' if boundary else 'BACKGROUND'} {moved}")


def reproduce_wheel(report: Results, scene: Scene) -> None:
    """The issue's failure: a wheel carrying a working click's window fields."""
    before = sample()
    bounds = window_state(before, scene.window)["bounds"]
    point = (bounds["X"] + 150, bounds["Y"] + 200)
    subprocess.run(
        [
            BUILD / "ScrollFixture",
            "wheel",
            str(scene.pid),
            str(scene.window),
            *map(str, point),
            str(bounds["X"]),
            str(bounds["Y"]),
            "-6",
        ],
        check=True,
        timeout=6,
    )
    time.sleep(0.8)
    after = sample()
    save("native-wheel-repro", {"before": before, "after": after})
    assert scene.title(after) == scene.title(before)
    assert '"wheel"' not in (EVIDENCE / "Scroll.log").read_text()
    report.record("native-wheel-repro", "NO EFFECT " + scene.title(after))


def engine_checks(report: Results, desktop: Desktop, engine: str) -> None:
    with engine_app(engine, "scroll.html") as pid, fixture("Cover", "partial", str(pid)) as cover:
        # Keep a strip of the target visible while its tree wakes, as the
        # click checks do. A completely covered cold window exposed no web content.
        bring_forward("Cover", cover)
        scene = Scene(desktop, pid, cover, "SkyTarget page=0", "SkySibling page=0")
        # Web content can arrive after the first observation wakes the tree.
        # Refresh only the observation.
        shot = desktop.observe(scene.window)
        if not any(e.get("name") == "Inner list" for e in shot["elements"]):
            time.sleep(2.4)
            element(desktop.observe(scene.window), "Inner list")
        for label, name, direction, moves, boundary in (
            ("page-top", "Page row 001", "up", set(), True),
            ("inner-top", "Inner list", "up", set(), True),
            ("inner", "Inner list", "down", {"inner"}, False),
            ("covered-inner", "Inner list", "down", {"inner"}, False),
            ("page", "Page row 001", "down", {"page"}, False),
        ):
            label = f"{engine}-{label}"
            # One scroll runs with the cover enclosing the whole target.
            bring_forward("Cover", cover, "full" if "covered" in label else "partial")
            moved = scene.scroll(
                label, name, direction, moves, boundary=boundary, covered="covered" in label
            )
            report.record(label, f"{'BOUNDARY' if boundary else 'BACKGROUND'} {moved}")
        cut_off(report, scene, engine)


def cut_off(report: Results, scene: Scene, engine: str) -> None:
    """A region the page cut off is refused before any write, then scrolled
    on the reported foreground path, which activates the target."""
    shot = scene.desktop.observe(scene.window)
    target = element(shot, "Inner list")
    before = sample()
    assert before["front"] == scene.cover
    result = scene.desktop.call(
        "desktop_scroll",
        **appshot_action_fences(shot),
        element_index=target["element_index"],
        direction="down",
        pages=3,
    )
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline and scene.title() == scene.title(before):
        time.sleep(0.08)
    time.sleep(0.4)
    after = sample()
    save(f"{engine}-cut-off", {"before": before, "after": after, "result": result})
    codes = [d["code"] for d in result["diagnostics"]]
    assert codes[:2] == ["BackgroundScrollUnavailable", "ProcessTargetedInputUnavailable"], codes
    assert "partly visible" in (result["diagnostics"][0]["details"] or "")
    assert after["front"] == scene.pid, "the fallback must report and perform activation"
    previous, current = positions(scene.title(before)), positions(scene.title(after))
    assert current["page"] == previous["page"] and current["inner"] > previous["inner"], (
        previous,
        current,
    )
    report.record(f"{engine}-cut-off", f"FOREGROUND FALLBACK {previous} -> {current}")


def run_scroll(report: Results, missing: set[str]) -> None:
    if missing:
        report.record("scroll", "BLOCKED " + ", ".join(sorted(missing)))
        return
    with daemon() as desktop:
        report.check("scroll_native", lambda: native_checks(report, desktop))
        for engine, runtime in (("chromium", "Chromium.tar"), ("electron", "Electron.zip")):
            report.check(
                f"scroll_{engine}",
                lambda engine=engine: engine_checks(report, desktop, engine),
                "" if (BUILD / runtime).is_file() else f"missing {runtime}",
            )
