"""Cursor panel order, clipping and recovery across displays.

Runs its own overlay host on a private socket over synthetic windows. It posts
no input, contacts no daemon and changes no display. Panel order, visible
pixels and capture exclusion are reported separately. See "Two displays" in
docs/features/agent-cursor-overlay.md.
"""

from __future__ import annotations

import argparse
import hashlib
import itertools
import json
import os
import platform
import queue
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

from macos_qa.overlay import lines, request
from macos_qa.probes import wait_for

Row = dict[str, Any]
Rect = tuple[float, float, float, float]
Point = tuple[float, float]

SOURCES = Path(__file__).resolve().parent
PHASES = ("primary", "external", "straddle", "move", "fullscreen", "reconnect", "observe")
MEASURED = ("primary", "external", "straddle")
EXIT = {"pass": 0, "fail": 1, "inconclusive": 3, "unavailable": 4}

SETTLE_S = 0.6  # The host checks its place every 100 ms.
HOLD_S = 0.9
RECOVERY_S = 5.0  # From a display change to panels that stay correct.
MOTION_GAP_MS = 300  # Longest misplacement while the target moves.
BURST_S = 2.0  # Display changes this close together are one event.
MAX_GAP_S = 0.3  # A longer pause between samples could hide a change.
REGION = (100.0, 80.0)  # Points captured around the cursor.
NOISE = 3.0  # Changed square points that still count as none.
GLYPH = 40.0  # Fewest changed square points in each half of a whole cursor.


class Unavailable(Exception):
    """The layout, grant or fixture state a phase needs is missing."""


# Verdicts, from samples alone.


@dataclass(frozen=True)
class Expect:
    """The panel directly above `above`, or no panel when `above` is None."""

    above: str | None
    covers: tuple[str, ...] = ()
    under: tuple[str, ...] = ()
    # Where `above` was put. None when the system may have moved it.
    frame: Rect | None = None


def home(tick: Row, role: str) -> int | None:
    """The display holding most of a window."""

    def shared(display: Row) -> float:
        (x, y, w, h), (a, b, c, d) = display["bounds"], tick["frames"][role]
        return max(0.0, min(x + w, a + c) - max(x, a)) * max(0.0, min(y + h, b + d) - max(y, b))

    if role not in tick["frames"] or not tick["displays"]:
        return None
    best = max(tick["displays"], key=shared)
    return best["id"] if shared(best) else None


def misplaced(tick: Row, expect: Expect) -> list[str]:
    displays = sorted(tuple(d["bounds"]) for d in tick["displays"])
    panels = sorted(tuple(p["bounds"]) for p in tick["panels"])
    if expect.above is None:
        return ["a panel is shown without its target"] if panels else []
    found = []
    if any(p not in displays for p in panels):
        found.append("a panel matches no display")
    elif panels != displays:
        found.append(f"{len(panels)} panels for {len(displays)} displays")
    # The list gives no settled order on a display holding less of the window.
    order = tick["orders"].get(str(home(tick, expect.above)), [])
    if expect.above not in order:
        return [*found, f"{expect.above} is not on its display"]
    asked = expect.frame or tick["frames"][expect.above]
    if any(abs(a - b) > 2 for a, b in zip(tick["frames"][expect.above], asked, strict=True)):
        found.append(f"{expect.above} is not where it was put")
    at = order.index(expect.above)
    if at == 0 or order[at - 1] != "panel":
        found.append(f"{order[at - 1] if at else 'nothing'} is directly above {expect.above}")
    found += [f"{c} is below the panel" for c in expect.covers if c in order[at:]]
    found += [f"{u} is not below {expect.above}" for u in expect.under if u not in order[at:]]
    return found + [f"{c} is not on the display" for c in expect.covers if c not in order]


def surroundings(seen: list[Row]) -> Row:
    """Keep global window enumeration separate from order on a common display."""

    def changes(key: str) -> int:
        return seen[-1][key] - seen[0][key] if seen else 0

    return {
        "foreground": sorted({t["front"] for t in seen}),
        "pointer_moved": any(t["pointer_moved"] for t in seen),
        "unrelated_reorders": changes("others_reordered"),
        "same_display_reorders": changes("same_display_reorders"),
        "hidden_titlebar_samples": sum(bool(t["hidden_titlebars"]) for t in seen),
    }


def judge(
    ticks: list[Row],
    calls: list[float],
    expect: Expect,
    started: float,
    held: float,
    ended: float,
    *,
    recovery_capabilities: Row | None = None,
) -> Row:
    """One case. `started` to `held` may be out of order, `held` to `ended` may not."""
    seen = [t for t in ticks if started <= t["time"] <= ended]
    hold = [t for t in seen if t["time"] >= held]
    times = [held, *(t["time"] for t in hold), ended]
    gap = max(b - a for a, b in itertools.pairwise(times))
    bad = [(t["time"], p) for t in seen if (p := misplaced(t, expect))]
    late = [c for c in calls if held <= c <= ended]
    problems = sorted({p for at, found in bad if at >= held for p in found})
    if late:
        problems.append(f"{len(late)} ordering requests after settling")
    context = surroundings(seen)
    if "host" in context["foreground"]:
        problems.append("the overlay host took the foreground")
    reorders = context["same_display_reorders"]
    if recovery_capabilities is not None:
        # macOS can move unrelated windows between displays on detach.
        # The running counter can already have advanced on the first hold sample.
        prior = next((t for t in reversed(seen) if t["time"] < held), None)
        if prior is not None and hold:
            gap = max(gap, hold[0]["time"] - prior["time"])
            reorders = hold[-1]["same_display_reorders"] - prior["same_display_reorders"]
        else:
            reorders = None
        context["settled_reorders"] = reorders
        # A panel can be ordered correctly without a surface to draw on.
        if hold:
            count = len(hold[-1]["displays"])
            expected = {
                "active_output_count": count,
                "rendered_output_count": count,
                "coverage": "full",
                "visible_overlay": True,
            }
            outputs = {key: recovery_capabilities.get(key) for key in expected}
            context.update(outputs)
            if outputs != expected:
                problems.append(f"the renderer has not recovered on all {count} displays")
    if reorders:
        problems.append("unrelated windows changed order on the same display")
    touched = any(t["input_idle"] < t["time"] - started for t in seen)
    sampled = reorders is not None and len(hold) >= 5 and gap <= MAX_GAP_S
    row = {
        "verdict": "fail" if problems else "pass",
        "problems": problems,
        "orders": hold[-1]["orders"] if hold else {},
        "order": hold[-1]["order"] if hold else [],
        "settled_ms": round((bad[-1][0] - started) * 1000) if bad else 0,
        "order_calls": sum(started <= c <= ended for c in calls),
        "order_calls_after_settle": len(late),
        "samples": len(hold),
        "longest_gap_ms": round(gap * 1000),
        **context,
        "physical_input": touched,
    }
    # Someone using the Mac can cover or raise anything, so such a failure says nothing.
    if not sampled or (problems and touched):
        row["verdict"] = "inconclusive"
    return row


def longest_misplacement(ticks: list[Row], expect: Expect) -> int:
    """Milliseconds of the longest unbroken run of misplaced samples."""
    longest, since = 0.0, None
    for tick in ticks:
        if misplaced(tick, expect):
            since = tick["time"] if since is None else since
            longest = max(longest, tick["time"] - since)
        else:
            if since is not None:
                longest = max(longest, tick["time"] - since)
            since = None
    return round(longest * 1000)


def layout(tick: Row) -> list[tuple[Any, ...]]:
    return sorted((tuple(d["bounds"]), d["scale"]) for d in tick["displays"])


def recovered(part: list[Row]) -> float | None:
    """When the panels were last put right, if a sampled hold then shows it.

    The owner may hide the cursor after that. That says nothing about recovery."""
    run: list[Row] = []
    found = None
    for tick in part:
        good = bool(tick["panels"]) and not misplaced(tick, Expect("target"))
        if run and (not good or tick["time"] - run[-1]["time"] > MAX_GAP_S):
            run = []
        if good:
            run.append(tick)
            if found is None and len(run) >= 5 and tick["time"] - run[0]["time"] >= HOLD_S:
                found = run[0]["time"]
        elif tick["panels"]:
            found = None
    return found


def transitions(ticks: list[Row]) -> list[Row]:
    """What another process's panels did after each display change.

    One reattach can attach, arrange and scale a display in turn. Recovery is
    timed from the last of those."""
    changes = [i for i in range(1, len(ticks)) if layout(ticks[i]) != layout(ticks[i - 1])]
    events: list[list[int]] = []
    for at in changes:
        if events and ticks[at]["time"] - ticks[events[-1][-1]]["time"] < BURST_S:
            events[-1].append(at)
        else:
            events.append([at])
    ends = [*(event[0] for event in events[1:]), len(ticks)][: len(events)]
    out = []
    for event, end in zip(events, ends, strict=True):
        at = event[-1]
        start, part = ticks[at]["time"], ticks[at:end]
        shown = [t for t in part if t["panels"]]
        bad = [t for t in shown if misplaced(t, Expect("target"))]
        settled = recovered(part)
        # A later test may move the target again. Also report the original
        # deadline plus hold, without removing later failures from the verdict.
        early = recovered([t for t in part if t["time"] - start <= RECOVERY_S + HOLD_S])
        row = {
            "display_changes": len(event),
            "displays_before": len(ticks[event[0] - 1]["displays"]),
            "displays_after": len(ticks[at]["displays"]),
            "observed_ms": round((part[-1]["time"] - start) * 1000),
            "samples_with_panel": len(shown),
            "samples_without_panel": len(part) - len(shown),
            "recovered_ms": None if settled is None else round((settled - start) * 1000),
            "recovery_window_ms": None if early is None else round((early - start) * 1000),
            # Seen at any time, so a pass can have some from before it recovered.
            "problems_seen": sorted({p for t in bad for p in misplaced(t, Expect("target"))}),
        }
        if bad and bad[-1]["time"] - start > RECOVERY_S:
            row["verdict"] = "fail"
        elif settled is None or settled - start > RECOVERY_S:
            # Hidden, poorly sampled, or cut short before the panels held.
            row["verdict"] = "inconclusive"
        else:
            row["verdict"] = "pass"
        out.append(row)
    return out


def overall(verdicts: list[str]) -> str:
    for verdict in ("fail", "inconclusive", "unavailable"):
        if verdict in verdicts:
            return verdict
    return "pass" if verdicts else "inconclusive"


def visible(exposed: Row, clipped: Row, control: Row, stray: Row | None) -> list[str]:
    """Problems in changed square points, each against the same hidden view.

    The whole cursor calibrates the clipped one, at this display's scale."""
    found = []
    if max(control["left"], control["right"]) > NOISE:
        found.append("the hidden view is not stable")
    if min(exposed["left"], exposed["right"]) < GLYPH:
        found.append("the whole cursor is not visible")
    if clipped["left"] > NOISE:
        found.append("the cursor shows over the cover")
    if clipped["right"] < exposed["right"] / 2:
        found.append("the uncovered part of the cursor is missing")
    if stray and max(stray["left"], stray["right"]) > NOISE:
        found.append("a cursor shows on the other display")
    return found


def smaller_side(control: Row, behind: Row, shown: Row, separate: bool) -> list[str]:
    """Compare the cursor over a target and over the same spot after the target moves."""
    if min(control.values()) < GLYPH:
        return ["the cursor was not visible on the second display before the move"]
    if separate:
        if max(behind.values()) > NOISE:
            return ["the sibling was not exposed where the target should be clipped"]
        if max(shown.values()) > NOISE:
            return ["the cursor shows over the sibling on a separate Space"]
    else:
        if min(behind.values()) < GLYPH:
            return ["the target did not cover the sibling across the shared edge"]
        if min(shown.values()) < GLYPH:
            return ["the cursor is missing on the smaller side of the target"]
    return []


# Places. All coordinates are global points from the main display's top left.


@dataclass(frozen=True)
class Place:
    target: Rect
    cursor: Point
    cover: Rect  # Its right edge passes through the cursor.
    aside: Rect
    beside: Rect
    sibling: Rect  # Over the cursor.
    menu: Rect
    bystander: Rect | None = None


def place(target: Rect, cursor: Point, **more: Any) -> Place:
    x, y, w, _ = target
    cx, cy = cursor
    return Place(
        target=target,
        cursor=cursor,
        cover=(cx - 220, cy - 130, 220, 260),
        aside=(x + w + 40, y + 380, 280, 200),
        beside=(x + w + 40, y, 380, 300),
        sibling=(cx - 120, cy - 90, 300, 200),
        menu=(cx - 40, cy - 50, 160, 120),
        **more,
    )


def within(display: Row, other: Row | None) -> Place:
    x, y, w, h = display["bounds"]
    if w < 1280 or h < 800:
        raise Unavailable("a display is smaller than 1280 x 800 points")
    bystander = (
        (other["bounds"][0] + 300, other["bounds"][1] + 200, 560.0, 380.0) if other else None
    )
    return place((x + 300, y + 200, 560, 380), (x + 580, y + 390), bystander=bystander)


def seam(left: Row, right: Row) -> tuple[float, float]:
    """The shared vertical edge, and the top of the part both displays have."""
    (x, y, w, h), (a, b, _, d) = left["bounds"], right["bounds"]
    top, bottom = max(y, b), min(y + h, b + d)
    if x + w != a or bottom - top < 800:
        raise Unavailable("the displays do not share a vertical edge of 800 points")
    return a, top


def straddling(left: Row, right: Row) -> dict[str, Place]:
    edge, top = seam(left, right)
    # Keep 220 points on the right for the pixel probe. With a narrower
    # fixture macOS 27 can pull the window back onto a single display.
    target = (edge - 980, top + 200, 1200.0, 380.0)
    return {
        name: place(target, (edge + dx, top + 390))
        for name, dx in (("left", -140), ("right", 120), ("seam", 0))
    }


# Processes.


class Child:
    """A fixture process that answers one line per command and ends with its stdin."""

    def __init__(self, command: list[str], log: Path):
        with log.open("ab") as errors:
            self.process = subprocess.Popen(
                command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors, text=True
            )
        self.replies: queue.Queue[str] = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        assert self.process.stdout
        for line in self.process.stdout:
            self.replies.put(line)

    def ask(self, *words: object, seconds: float = 8) -> Row:
        assert self.process.stdin
        self.process.stdin.write(" ".join(map(str, words)) + "\n")
        self.process.stdin.flush()
        try:
            reply = json.loads(self.replies.get(timeout=seconds))
        except queue.Empty:
            raise Unavailable(f"the fixture did not finish {words[0]}") from None
        if "error" in reply:
            raise Unavailable(f"{words[0]}: {reply['error']}")
        return reply

    def close(self) -> None:
        stop(self.process)


def stop(process: subprocess.Popen[Any]) -> None:
    if process.stdin:
        process.stdin.close()
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


class Session:
    def __init__(self, options: argparse.Namespace, output: Path):
        self.options, self.output = options, output
        self.tool = str(options.tools / "PanelRecovery")
        self.cases: list[Row] = []
        self.pixels: list[Row] = []
        self.exclusion: list[Row] = []
        self.pids: list[int] = []
        self.windows: dict[str, int] = {}
        self.owners: dict[str, Child] = {}
        self.sequence = 0
        self.watch = self.trace = output / "unset"
        self.socket = Path()
        self.host = 0

    # Displays

    def displays(self) -> Row:
        return json.loads(subprocess.check_output([self.tool, "displays"], timeout=10))

    def pair(self) -> tuple[Row, Row | None]:
        found = self.displays()["displays"]
        primary = next(d for d in found if d["main"])
        others = [d for d in found if not d["main"]]
        if len(others) > 1:
            raise Unavailable("more than two displays are active")
        other, wanted = others[0] if others else None, self.options.external_scale
        if wanted and not other:
            raise Unavailable("no second display is active")
        if wanted and other and other["scale"] != wanted:
            raise Unavailable(f"the second display is at scale {other['scale']}, not {wanted}")
        return primary, other

    def external(self) -> tuple[Row, Row]:
        primary, other = self.pair()
        if not other:
            raise Unavailable("no second display is active")
        return primary, other

    # Windows and hosts

    @contextmanager
    def fixtures(self, *, bystander: bool) -> Iterator[None]:
        groups = [("target", "sibling"), ("cover", "menu")] + [("bystander",)] * bystander
        with ExitStack() as stack:
            for roles in groups:
                child = Child([self.tool, "windows", *roles], self.output / "fixtures.log")
                stack.callback(child.close)
                self.pids.append(child.process.pid)
                self.owners.update(dict.fromkeys(roles, child))
            yield

    def frame(self, role: str, where: Rect) -> None:
        self.windows[role] = self.owners[role].ask("frame", role, *where)["window"]

    def front(self, role: str) -> None:
        self.owners[role].ask("front", role)

    def arrange(self, at: Place) -> None:
        # Windows without a number yet still need one for the sampler.
        self.frame("menu", at.menu)
        self.owners["menu"].ask("out", "menu")
        self.frame("cover", at.aside)
        self.frame("sibling", at.beside)
        if at.bystander and "bystander" in self.owners:
            self.frame("bystander", at.bystander)
        self.frame("target", at.target)

    @contextmanager
    def overlay(self, name: str, *, shareable: bool = False) -> Iterator[None]:
        """A host with its order trace, and a sampler that knows both."""
        # An operator's switches must not change the host under test.
        env = {k: v for k, v in os.environ.items() if not k.startswith(("SKY_CUA_", "DYLD_"))}
        self.trace = self.output / f"{name}-orders.jsonl"
        self.watch = self.output / f"{name}-windows.jsonl"
        env["DYLD_INSERT_LIBRARIES"] = str(self.options.tools / "OrderTrace.dylib")
        env["SKY_CUA_QA_ORDER_TRACE"] = str(self.trace)
        if shareable:
            env["SKY_CUA_OVERLAY_CAPTURE_EXCLUSION"] = "off"
        with ExitStack() as stack:
            # A socket path has at most 103 bytes, too few for most evidence folders.
            folder = tempfile.mkdtemp(prefix="sky-panel-", dir="/tmp")
            stack.callback(shutil.rmtree, folder)
            self.socket = Path(folder) / "host.sock"
            with (self.output / f"{name}-host.log").open("ab") as log:
                host = subprocess.Popen(
                    [self.options.overlay_host, "serve", "--socket", str(self.socket)],
                    stdin=subprocess.DEVNULL,
                    stdout=log,
                    stderr=log,
                    env=env,
                )
            stack.callback(stop, host)
            self.host = host.pid
            self.pids.append(host.pid)
            wait_for(self.socket.is_socket, "the overlay host socket")
            capabilities = self.ping()["capabilities"]
            roles = [f"{window}={role}" for role, window in self.windows.items()]
            stack.enter_context(self.watching(host.pid, roles))
            self.exclusion.append(
                {
                    "host": name,
                    "claims_exclusion": capabilities["capture_exclusion"],
                    "backend": capabilities.get("backend"),
                }
            )
            yield
            # What the window server says, next to what the host claims.
            shared = {p["sharing"] for t in lines(self.watch) for p in t["panels"]}
            self.exclusion[-1]["window_server_sharing"] = sorted(shared)
            request(self.socket, {"kind": "shutdown"})

    @contextmanager
    def watching(self, host: int, roles: list[str]) -> Iterator[None]:
        command = [self.tool, "watch", str(self.watch), str(host), *roles]
        child = Child(command, self.output / "watch.log")
        try:
            wait_for(lambda: bool(lines(self.watch)), "the first window sample")
            yield
        finally:
            child.close()

    # Requests

    def ping(self) -> Row:
        return request(self.socket, {"kind": "ping"})

    def show(self, role: str, cursor: Point) -> None:
        self.sequence += 1
        point = {"x": cursor[0], "y": cursor[1], "coordinate_space": "desktop_logical"}
        state = {
            "visible": True,
            "sequence": self.sequence,
            "updated_at_ms": 0,
            "native_point": point,
            "window_handle": str(self.windows[role]),
        }
        reply = request(self.socket, {"kind": "show", "state": state})
        assert reply["ok"], reply

    def hide(self) -> None:
        self.sequence += 1
        reply = request(self.socket, {"kind": "hide", "sequence": self.sequence})
        assert reply["applied_sequence"] == self.sequence, reply

    def arrive(self, cursor: Point) -> None:
        def there() -> bool:
            motion = self.ping().get("motion")
            return bool(
                motion
                and motion["settled"]
                and abs(motion["x"] - cursor[0]) < 1.5
                and abs(motion["y"] - cursor[1]) < 1.5
            )

        # The cursor travels at most 950 points a second, here over up to 4300.
        wait_for(there, "the cursor arrived", seconds=8)

    # Cases

    def record(self, name: str, row: Row, rows: list[Row] | None = None) -> Row:
        row = {"case": name, **row}
        (self.cases if rows is None else rows).append(row)
        print(json.dumps(row), flush=True)
        return row

    def case(
        self,
        name: str,
        expect: Expect,
        act: Callable[[], object] = lambda: None,
        *,
        cursor: Point | None = None,
        settle: float = SETTLE_S,
        layout_changed_at: float | None = None,
    ) -> Row:
        started = time.time() if layout_changed_at is None else layout_changed_at
        act()
        if cursor:
            self.arrive(cursor)
        time.sleep(settle)
        held = time.time()
        time.sleep(HOLD_S)
        ended = time.time()
        wait_for(lambda: lines(self.watch)[-1]["time"] > ended, "a later window sample")
        calls = [c["time"] for c in lines(self.trace)]
        assert calls, "the order trace recorded nothing, so silence would prove nothing"
        row = judge(
            lines(self.watch),
            calls,
            expect,
            started,
            held,
            ended,
            recovery_capabilities=self.ping()["capabilities"]
            if layout_changed_at is not None
            else None,
        )
        return self.record(name, row)

    def stack(self, prefix: str, at: Place) -> None:
        """The order of every fixture around one resting cursor."""
        over = Expect("target", frame=at.target)

        def shown() -> None:
            self.arrange(at)
            self.show("target", at.cursor)

        self.case(f"{prefix}: shown", over, shown, cursor=at.cursor)

        def sibling() -> None:
            self.frame("sibling", at.sibling)

        self.case(f"{prefix}: sibling raised", replace(over, covers=("sibling",)), sibling)
        raised = replace(over, under=("sibling",))
        self.case(f"{prefix}: target raised", raised, lambda: self.front("target"))
        self.frame("sibling", at.beside)

        covered = replace(over, covers=("cover",))
        self.case(f"{prefix}: cover raised", covered, lambda: self.frame("cover", at.cover))
        self.frame("cover", at.aside)
        # A window at a menu's level. Opening a real menu would take the keyboard.
        menu = replace(over, covers=("menu",))
        self.case(f"{prefix}: menu-level window", menu, lambda: self.frame("menu", at.menu))
        self.owners["menu"].ask("out", "menu")

    def measure(self, prefix: str, at: Place, *, right: Place | None = None) -> None:
        """What a shareable cursor looks like, over this check's windows only."""
        if not self.displays()["screen_capture"]:
            self.record(
                prefix, {"verdict": "unavailable", "problems": ["no screen grant"]}, self.pixels
            )
            return
        reader = Child([self.tool, "pixels"], self.output / "pixels.log")
        self.arrange(at)
        try:
            wait_for(lambda: bool(lines(self.watch)), "window samples")
            row = self.compare(reader, at, right)
        finally:
            reader.close()
        self.record(prefix, row, self.pixels)

    def compare(self, reader: Child, at: Place, right: Place | None) -> Row:
        x, y = at.cursor
        region = (x - REGION[0] / 2, y - REGION[1] / 2, *REGION)
        fixtures = [self.windows[r] for r in ("target", "cover")]
        unclear: list[str] = []

        def take(name: str, where: Rect, windows: list[int], *, panel: bool, scene: str) -> float:
            time.sleep(SETTLE_S)
            tick = lines(self.watch)[-1]
            ids = [p["window"] for p in tick["panels"]]
            if bool(ids) != panel:
                unclear.append(f"{name}: the panel was {'missing' if panel else 'still shown'}")
            order = tick["orders"].get(str(home(tick, scene)), [])
            if "other" in order[: order.index(scene)] if scene in order else True:
                unclear.append(f"{name}: an unrelated window may cover the fixture")
            shot = reader.ask("take", name, *where, *windows, *ids)
            if shot["windows"] != len(windows) + len(ids):
                unclear.append(f"{name}: captured {shot['windows']} windows")
            if not panel and not shot["flat"]:
                unclear.append(f"{name}: the fixture is not flat")
            return shot["scale"]

        def changed(a: str, b: str, scale: float) -> Row:
            row = reader.ask("diff", a, b)
            return {k: round(row[k] / scale**2, 1) for k in ("left", "right")}

        seen: dict[str, Row] = {}
        scale = 1.0
        for scene in ("exposed", "clipped"):
            self.frame("cover", at.aside if scene == "exposed" else at.cover)
            scale = take(f"{scene}-hidden", region, fixtures, panel=False, scene="target")
            if scene == "exposed":
                take("control", region, fixtures, panel=False, scene="target")
                seen["control"] = changed("exposed-hidden", "control", scale)
            self.show("target", at.cursor)
            self.arrive(at.cursor)
            take(scene, region, fixtures, panel=True, scene="target")
            seen[scene] = changed(f"{scene}-hidden", scene, scale)
            if scene == "exposed" and at.bystander and "bystander" in self.windows:
                # The same spot on the other display, where a panel drawing in
                # the wrong coordinates would put the cursor.
                bx, by, _, _ = at.bystander
                spot = (bx + x - at.target[0] - 50, by + y - at.target[1] - 40, *REGION)
                other = [self.windows["bystander"]]
                take("other", spot, other, panel=True, scene="bystander")
                self.hide()
                factor = take("other-hidden", spot, other, panel=False, scene="bystander")
                seen["other_display"] = changed("other-hidden", "other", factor)
            else:
                self.hide()
        found = visible(
            seen["exposed"], seen["clipped"], seen["control"], seen.get("other_display")
        )
        if right:
            # Start on the right, then move most of the window to the left
            # under a stationary cursor. A contrasting sibling stays behind.
            separate = self.separate()
            rx, ry = right.cursor
            spot = (rx - REGION[0] / 2, ry - REGION[1] / 2, *REGION)
            self.frame("cover", right.aside)
            self.frame("sibling", right.sibling)
            self.frame("target", (rx - 100, *right.target[1:]))
            sibling = [self.windows["sibling"]]
            both = [*sibling, self.windows["target"]]
            factor = take("sibling", spot, sibling, panel=False, scene="sibling")
            take("before", spot, both, panel=False, scene="target")
            if min(changed("sibling", "before", factor).values()) < GLYPH:
                unclear.append("the target did not cover the sibling before the move")
            self.show("target", right.cursor)
            self.arrive(right.cursor)
            take("before-shown", spot, both, panel=True, scene="target")
            self.frame("target", right.target)
            take("across-shown", spot, both, panel=True, scene="target")
            if lines(self.watch)[-1]["frames"].get("target") != list(right.target):
                unclear.append("the window did not settle across the edge")
            self.hide()
            take("across", spot, both, panel=False, scene="target")
            seen["before_move"] = changed("before", "before-shown", factor)
            seen["over_sibling"] = changed("sibling", "across", factor)
            seen["after_move"] = changed("across", "across-shown", factor)
            found += smaller_side(
                seen["before_move"], seen["over_sibling"], seen["after_move"], separate
            )
        verdict = "inconclusive" if unclear else "fail" if found else "pass"
        return {
            "verdict": verdict,
            "problems": found + unclear,
            "scale": scale,
            "changed_square_points": seen,
        }

    # Phases

    def on_one(self, name: str, display: Row, other: Row | None) -> None:
        at = within(display, other)
        with self.fixtures(bystander=bool(other)):
            self.arrange(at)
            if self.options.pixels:
                with self.overlay(f"{name}-shareable", shareable=True):
                    self.measure(name, at)
            with self.overlay(name):
                self.stack(name, at)

    def primary(self) -> None:
        display, other = self.pair()
        self.on_one("primary", display, other)

    def second(self) -> None:
        display, other = self.external()
        self.on_one("external", other, display)

    def straddle(self) -> None:
        places = self.seam_places()
        with self.fixtures(bystander=False):
            self.arrange(places["left"])
            if self.options.pixels:
                with self.overlay("straddle-shareable", shareable=True):
                    self.measure("straddle", places["left"], right=places["right"])
            with self.overlay("straddle"):
                self.stack("straddle left", places["left"])
                for side in ("right", "seam"):
                    at = places[side]
                    self.arrange(at)

                    def show(at: Place = at) -> None:
                        self.show("target", at.cursor)

                    expect = Expect("target", frame=at.target)
                    self.case(f"straddle {side}: shown", expect, show, cursor=at.cursor)

    def seam_places(self) -> dict[str, Place]:
        left, right = sorted(self.external(), key=lambda d: d["bounds"][0])
        return straddling(left, right)

    def slide(self, name: str, to: Place) -> None:
        """Move the target under a resting cursor, then send the cursor after it."""
        started = time.time()
        self.owners["target"].ask("slide", "target", *to.target, 60, seconds=15)
        ended = time.time()
        wait_for(lambda: lines(self.watch)[-1]["time"] > ended, "a later window sample")
        moving = [t for t in lines(self.watch) if started <= t["time"] <= ended]
        worst = longest_misplacement(moving, Expect("target"))
        touched = any(t["input_idle"] < t["time"] - started for t in moving)
        context = surroundings(moving)
        failed = (
            worst > MOTION_GAP_MS
            or context["same_display_reorders"]
            or "host" in context["foreground"]
        )
        places = len({tuple(t["frames"].get("target", ())) for t in moving})
        unsure = len(moving) < 20 or places < 10 or (failed and touched)
        row = {
            "verdict": "inconclusive" if unsure else "fail" if failed else "pass",
            "longest_misplacement_ms": worst,
            "order_calls": sum(started <= c["time"] <= ended for c in lines(self.trace)),
            "samples": len(moving),
            "places": places,
            "physical_input": touched,
            **context,
        }
        self.record(f"{name}: moving", row)
        arrived = Expect("target", frame=to.target)
        self.case(f"{name}: moved", arrived)

        def follow() -> None:
            self.show("target", to.cursor)

        self.case(f"{name}: cursor follows", arrived, follow, cursor=to.cursor)

    def move(self) -> None:
        display, other = self.pair()
        start = within(display, other)
        x, y, w, h = start.target
        near = replace(start, target=(x + 60, y + 60, w, h), cursor=(x + 340, y + 250))
        stops = {"within the display": near}
        if other:
            stops["to the second display"] = within(other, display)
            # Sliding preserves the 560 pt width. Leave 80 pt across the edge.
            left, right = sorted((display, other), key=lambda d: d["bounds"][0])
            edge, top = seam(left, right)
            stops["onto the edge"] = place(
                (edge - w + 80, top + 200, w, h), (edge - 140, top + 390)
            )
            stops["back to the main display"] = start
        with self.fixtures(bystander=False):
            self.arrange(start)
            with self.overlay("move"):

                def show() -> None:
                    self.show("target", start.cursor)

                shown = Expect("target", frame=start.target)
                self.case("move: shown", shown, show, cursor=start.cursor)
                for name, to in stops.items():
                    self.slide(name, to)

    def fullscreen(self) -> None:
        if self.options.on == "external":
            other, display = self.external()
        else:
            display, other = self.pair()
        at = within(display, other)
        with self.fixtures(bystander=bool(other)):
            self.arrange(at)
            with self.overlay("fullscreen"):
                self.full(f"{self.options.on} full screen", at, separate=self.separate())

    def separate(self) -> bool:
        separate = bool(self.displays()["separate_spaces"])
        fixture = self.owners["target"].ask("spaces", "target")
        if separate != fixture["separate_spaces"]:
            raise Unavailable("the display probe and AppKit fixture disagree on separate Spaces")
        return separate

    def full(self, prefix: str, at: Place, *, separate: bool) -> None:
        target, sibling = self.owners["target"], self.owners["sibling"]
        beside = (at.beside[0] + 150, at.beside[1] + 150)

        def show(role: str, cursor: Point) -> Callable[[], None]:
            return lambda: self.show(role, cursor)

        before = Expect("target", frame=at.target)
        self.case(f"{prefix}: before", before, show("target", at.cursor), cursor=at.cursor)
        try:
            entered = self.case(
                f"{prefix}: entered",
                Expect("target"),
                lambda: target.ask("fullscreen", "target", seconds=10),
                settle=1.5,
            )
            tick = lines(self.watch)[-1]
            area = next(d["bounds"] for d in tick["displays"] if d["id"] == home(tick, "target"))
            frame = tick["frames"].get("target", [0, 0, 0, 0])
            # Beside a camera housing, full screen starts below the menu bar's height.
            if frame[2] != area[2] or frame[3] < area[3] * 0.9:
                entered["verdict"] = "inconclusive"
                entered["problems"].append("the target does not fill its display")
            # The sibling stayed on the Space behind.
            self.case(f"{prefix}: off-Space window", Expect(None), show("sibling", beside))
            if at.bystander and separate:
                spot = (at.bystander[0] + 280, at.bystander[1] + 190)
                name = f"{prefix}: window on the other display"
                self.case(name, Expect("bystander"), show("bystander", spot), cursor=spot)
                self.case(f"{prefix}: off-Space again", Expect(None), show("sibling", beside))
        finally:
            target.ask("windowed", "target", seconds=10)
        # Nothing shows the cursor again: returning to the Space must be enough.
        self.case(f"{prefix}: Space returned", Expect("sibling"), settle=2.0)
        sibling.ask("front", "target")
        name = f"{prefix}: target again"
        self.case(name, Expect("target"), show("target", at.cursor), cursor=at.cursor)

    def reconnect(self) -> None:
        """One host across a detach and a reattach, each done by the operator."""
        main, other = self.external()
        at, before = within(other, main), [main, other]
        with self.fixtures(bystander=True):
            self.arrange(at)
            with self.overlay("reconnect"):

                def show() -> None:
                    self.show("target", at.cursor)

                placed = Expect("target", frame=at.target)
                self.case("reconnect: before", placed, show, cursor=at.cursor)
                # What `observe` needs to sample this same host from outside.
                observed = {"host_pid": self.host, "target_window": self.windows["target"]}
                print(json.dumps(observed), flush=True)
                for step, count in (("detach", 1), ("reattach", 2)):
                    print(f"ACTION: {step} the second display now", flush=True)
                    changed = self.until(count)
                    # The system may have moved the window, and it stays the target.
                    budget = RECOVERY_S - (time.time() - changed)
                    name = f"reconnect: after {step}"
                    self.case(
                        name, Expect("target"), settle=max(budget, 0), layout_changed_at=changed
                    )
                main, other = self.external()
                restored = [d["bounds"] for d in before] == [main["bounds"], other["bounds"]]
                self.cases[-1]["layout_restored"] = restored
                at = within(other, main)
                # Showing the cursor again can repair a stalled host. Move
                # the target both ways before sending another state update.
                for side, dest in (("primary", within(main, other)), ("external", at)):
                    self.case(
                        f"reconnect: move to {side}",
                        Expect("target", frame=dest.target),
                        lambda dest=dest: self.frame("target", dest.target),
                        settle=MOTION_GAP_MS / 1000,
                    )
                self.stack("reconnect", at)
                self.full("reconnect full screen", at, separate=self.separate())

    def until(self, count: int) -> float:
        wait_for(
            lambda: len(lines(self.watch)[-1]["displays"]) == count,
            f"{count} active displays",
            seconds=self.options.wait,
        )
        ticks = lines(self.watch)
        at = len(ticks) - 1
        while len(ticks[at - 1]["displays"]) == count:
            at -= 1
        return ticks[at]["time"]

    def observe(self) -> None:
        """Sample another process's panels. Shows nothing and asks nothing of it."""
        self.watch = self.output / "observe-windows.jsonl"
        stopping = threading.Event()
        for number in (signal.SIGINT, signal.SIGTERM):
            signal.signal(number, lambda *_: stopping.set())
        with self.watching(self.options.host_pid, [f"{self.options.target_window}=target"]):
            print("OBSERVING: change the displays now. Ctrl-C finishes early.", flush=True)
            stopping.wait(self.options.seconds)
        ticks = lines(self.watch)
        if not any(t["panels"] for t in ticks):
            raise Unavailable("that process never showed a panel")
        for index, row in enumerate(transitions(ticks), 1):
            self.record(f"observe: change {index}", row)
        if not self.cases:
            raise Unavailable("the displays did not change")


def run(options: argparse.Namespace) -> str:
    output: Path = options.output
    output.mkdir(mode=0o700)
    session = Session(options, output)
    report: Row = {
        "phase": options.phase,
        "os": platform.mac_ver()[0],
        "started": time.time(),
        "order_requests": "not observable" if options.phase == "observe" else "traced",
        "layout_before": session.displays(),
    }
    if options.phase != "observe":
        report["overlay_sha256"] = options.overlay_sha256
    phases = {"external": session.second}
    error = None
    try:
        phases.get(options.phase, getattr(session, options.phase, session.primary))()
    except (Unavailable, TimeoutError) as reason:
        # A timeout is a missing observation. Only a sample can be a failure.
        error = "unavailable" if isinstance(reason, Unavailable) else "inconclusive"
        report["stopped"] = str(reason)
    finally:
        left = [str(p) for p in session.pids]
        report["windows_left"] = json.loads(
            subprocess.check_output([session.tool, "left", *left], timeout=10)
        )["windows"]
        report["layout_after"] = session.displays()
        verdicts = [r["verdict"] for r in (*session.cases, *session.pixels)]
        verdicts += [error] if error else []
        verdicts += ["fail"] if report["windows_left"] else []
        report.update(
            verdict=overall(verdicts) if sys.exc_info()[0] is None else "inconclusive",
            order=session.cases,
            visible_pixels=session.pixels or "not measured",
            capture_exclusion=session.exclusion or "not measured",
            ended=time.time(),
        )
        (output / "report.json").write_text(json.dumps(report, indent=2))
    summary = {k: report.get(k) for k in ("phase", "verdict", "stopped", "windows_left")}
    print(json.dumps(summary), flush=True)
    return report["verdict"]


def build(tools: Path) -> None:
    """Compiles the fixture and the order trace. Shows nothing."""
    tools.mkdir(mode=0o700, parents=True, exist_ok=True)
    target = ("-target", "arm64-apple-macosx14.0")
    library = ("-dynamiclib", "-fobjc-arc", "-framework", "AppKit")
    commands = (
        ("swiftc", *target, SOURCES / "PanelRecovery.swift", "-o", tools / "PanelRecovery"),
        ("clang", *target, *library, SOURCES / "OrderTrace.m", "-o", tools / "OrderTrace.dylib"),
    )
    for command in commands:
        subprocess.run(["xcrun", *command], check=True)


def new_private(value: str) -> Path:
    path = Path(value).expanduser().resolve()
    if path.exists() or any((parent / ".git").exists() for parent in path.parents):
        raise argparse.ArgumentTypeError("must be a new directory outside any repository")
    return path


def existing(value: str) -> Path:
    path = Path(value).expanduser().resolve()
    if not path.exists():
        raise argparse.ArgumentTypeError("does not exist")
    return path


def parse(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="macos_qa.panel_recovery", description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("build", "displays", "run"):
        command = commands.add_parser(name)
        command.add_argument("--tools", type=Path if name == "build" else existing, required=True)
    command = commands.choices["run"]
    command.add_argument("--phase", choices=PHASES, required=True)
    command.add_argument("--output", type=new_private, required=True)
    command.add_argument("--real-desktop", action="store_true", help="Required outside Sky Box")
    command.add_argument("--overlay-host", type=existing)
    command.add_argument("--overlay-sha256")
    command.add_argument("--external-scale", type=float, help="Stop unless this is its scale")
    command.add_argument("--on", choices=("primary", "external"), default="primary")
    command.add_argument("--pixels", action="store_true", help="Also measure the fixtures' pixels")
    command.add_argument("--wait", type=float, default=180, help="Seconds for each reconnect step")
    command.add_argument("--host-pid", type=int, help="observe: the overlay host to sample")
    command.add_argument("--target-window", type=int, help="observe: its target window number")
    command.add_argument("--seconds", type=float, default=180, help="observe: the longest run")
    options = parser.parse_args(argv)
    options.tools = options.tools.expanduser().resolve()
    if options.command != "run":
        return options
    if os.environ.get("SKY_BOX") != "1" and not options.real_desktop:
        parser.error("this shows windows: pass --real-desktop outside a Sky Box guest")
    if options.pixels and options.phase not in MEASURED:
        parser.error(f"--pixels applies to {', '.join(MEASURED)}")
    if options.phase == "observe":
        if not (options.host_pid and options.target_window):
            parser.error("observe needs --host-pid and --target-window")
        return options
    if not (options.overlay_host and options.overlay_sha256):
        parser.error("this phase needs --overlay-host and --overlay-sha256")
    if hashlib.sha256(options.overlay_host.read_bytes()).hexdigest() != options.overlay_sha256:
        parser.error("--overlay-host does not match --overlay-sha256")
    return options


def main(argv: list[str] | None = None) -> int:
    options = parse(argv)
    os.umask(0o077)
    if options.command == "build":
        build(options.tools)
        return 0
    os.environ["SKY_CUA_PANEL_RECOVERY"] = "1"
    if options.command == "displays":
        subprocess.run([options.tools / "PanelRecovery", "displays"], check=True, timeout=10)
        return 0

    def interrupted(*_: object) -> None:
        raise KeyboardInterrupt

    for number in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, interrupted)
    return EXIT[run(options)]


if __name__ == "__main__":
    sys.exit(main())
