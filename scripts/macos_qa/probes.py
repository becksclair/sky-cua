"""Run macOS desktop probes in the disposable Sky Box guest only."""

from __future__ import annotations

import atexit
import ctypes
import hashlib
import json
import os
import plistlib
import re
import selectors
import shutil
import statistics
import subprocess
import threading
import time
import traceback
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from functools import cache
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
BUILD = ROOT / "target/macos-qa"
EVIDENCE = ROOT / "evidence"
CONTROL = ROOT / "control"


def wait_for(predicate: Callable[[], bool], description: str, seconds: float = 10) -> None:
    deadline = time.monotonic() + seconds
    while not predicate():
        if time.monotonic() > deadline:
            raise TimeoutError(description)
        time.sleep(0.05)


def send_command(command: Path, text: str) -> None:
    """Hand a polling fixture a whole command. It would act on a half-written one."""
    pending = command.with_name(command.name + ".tmp")
    pending.write_text(text)
    pending.replace(command)


class Sampler:
    """One long-lived `Fixture sample-serve`, so a poll doesn't launch a process."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.child: subprocess.Popen[bytes] | None = None

    def sample(self, *point: float, timeout: float = 4) -> dict[str, Any]:
        request = (" ".join(map(str, point)) + "\n").encode()
        with self.lock:
            try:
                child, reply = self.ask(request, timeout)
                if not reply:
                    # A sample changes nothing, so a replacement can answer it once.
                    self.stop()
                    child, reply = self.ask(request, timeout)
                if not reply:
                    raise subprocess.CalledProcessError(child.wait(), child.args)
            except BaseException:
                # A late reply would otherwise answer the next request.
                self.stop()
                raise
        return json.loads(reply)

    def ask(self, request: bytes, timeout: float) -> tuple[subprocess.Popen[bytes], bytes]:
        """The child and its reply line, which is empty when the child has gone."""
        if self.child is None:
            command = [BUILD / "Fixture", "sample-serve"]
            self.child = subprocess.Popen(
                command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0
            )
        child = self.child
        assert child.stdin and child.stdout
        reply = b""
        deadline = time.monotonic() + timeout
        with selectors.DefaultSelector() as ready:
            ready.register(child.stdout, selectors.EVENT_READ)
            try:
                child.stdin.write(request)
            except BrokenPipeError:
                return child, b""
            while not reply.endswith(b"\n"):
                if not ready.select(max(0, deadline - time.monotonic())):
                    raise subprocess.TimeoutExpired(child.args, timeout)
                chunk = os.read(child.stdout.fileno(), 1 << 16)
                if not chunk:
                    return child, b""
                reply += chunk
        return child, reply

    def stop(self) -> None:
        child, self.child = self.child, None
        if child:
            child.kill()
            child.communicate()


SAMPLER = Sampler()
atexit.register(SAMPLER.stop)


def sample(*point: float) -> dict[str, Any]:
    return SAMPLER.sample(*point)


@contextmanager
def process(
    name: str, command: list[str], *, output: Path = EVIDENCE, **kwargs: Any
) -> Iterator[int]:
    with (
        (output / f"{name}.log").open("a") as log,
        subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT, **kwargs) as proc,
    ):
        try:
            yield proc.pid
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


@contextmanager
def fixture(role: str, *args: str, binary: str | None = None) -> Iterator[int]:
    # Distinct application identities make foreground changes and AX ownership observable.
    contents = CONTROL / f"{role}.app/Contents"
    contents.mkdir(parents=True, exist_ok=True)
    (contents / "MacOS").mkdir(exist_ok=True)
    executable = contents / "MacOS" / role
    # Unlink before copying so Apple Silicon AMFI never sees an in-place
    # rewrite on a vnode with a cached code signature.
    executable.unlink(missing_ok=True)
    shutil.copy2(
        BUILD / (binary or (role if role in ("Shortcuts", "Gestures") else "Fixture")), executable
    )
    (contents / "Info.plist").write_bytes(
        plistlib.dumps(
            {
                "CFBundleName": role,
                "CFBundleExecutable": role,
                "CFBundlePackageType": "APPL",
                "CFBundleIdentifier": f"org.sky-cua.qa.{role}",
            }
        )
    )
    with process(role, [str(executable), role, str(CONTROL), *args]) as pid:
        wait_for(
            lambda: any(w["pid"] == pid and w["layer"] == 0 for w in sample()["windows"]),
            f"{role} window did not appear",
        )
        yield pid


def let_sharing_notice_pass() -> None:
    """Call this after the first capture, then bring the target forward again.

    Within about four seconds the guest announces that its screen is shared. The
    notice hides, returns and takes the keyboard focus from the front window,
    which still counts as frontmost.
    """
    deadline = time.monotonic() + 40
    seen = time.monotonic()
    while time.monotonic() < seen + 6:
        if any(w["owner"] == "SSMenuAgent" for w in sample()["windows"]):
            seen = time.monotonic()
            assert seen < deadline, "the screen sharing notice stayed"
        time.sleep(0.1)


def stable_target(pid: int, x: float, y: float) -> None:
    # A single front sample missed late guest activation after capture.
    # Do not reactivate the target or interact with whatever displaced it.
    until = time.monotonic() + 5
    while True:
        state = sample(x, y)
        assert state["front"] == pid and state["hit"] == pid, "focus lost before arming"
        assert state["buttons"] == state["modifiers"] == 0
        if time.monotonic() >= until:
            return
        time.sleep(0.25)


def bring_forward(role: str, pid: int, level: str = "normal") -> None:
    command = CONTROL / role
    send_command(command, level)
    wait_for(lambda: not command.exists(), f"{role} did not consume {level}")
    if sample()["front"] != pid:
        subprocess.run([BUILD / "Fixture", "front", str(pid), role], check=True, timeout=5)
    try:
        wait_for(lambda: sample()["front"] == pid, f"{role} not active", 3)
    except TimeoutError:
        (EVIDENCE / f"{role}-focus.json").write_text(json.dumps(sample(), indent=2))
        raise


@cache
def live_tests() -> dict[str, tuple[Path, str]]:
    """The staged executable and full name of each ignored live test."""
    found: dict[str, tuple[Path, str]] = {}
    for binary in sorted((BUILD / "tests").iterdir()):
        listing = subprocess.check_output(
            [binary, "--list", "--ignored", "--format", "terse"], text=True, timeout=60
        )
        for line in listing.splitlines():
            test = line.removesuffix(": test")
            name = test.rpartition("::")[2]
            if test != line and name.startswith("live_"):
                assert name not in found, f"Two live tests are named {name}"
                found[name] = binary, test
    return found


def probe(name: str, **env: str) -> str:
    path = EVIDENCE / f"live_{name}.log"
    binary, test = live_tests()[f"live_{name}"]
    with path.open("w") as log:
        subprocess.run(
            [binary, "--exact", test, "--ignored", "--nocapture"],
            # Cargo and nextest both run a test in its package directory.
            cwd=ROOT / "crates" / binary.name,
            stdout=log,
            stderr=subprocess.STDOUT,
            env={**os.environ, **env},
            timeout={
                "preview_authority": 175,
                "preview_regions": 300,
                "observation_fence": 420,
                "operator_session": 400,
            }.get(name, 60),
            check=True,
        )
    output = path.read_text()
    assert f"::live_{name} ... ok" in output and "test result: ok. 1 passed; 0 failed" in output, (
        f"Probe did not run: {name}"
    )
    return output


def probe_digests() -> dict[str, str]:
    """Identifies the staged test executables in a receipt."""
    return {
        binary.name: hashlib.sha256(binary.read_bytes()).hexdigest()
        for binary in sorted((BUILD / "tests").iterdir())
    }


def front_process(target: int, cover: int, *, accessibility: bool) -> None:
    name = "front_process_tracks_without_run_loop"
    log = EVIDENCE / f"live_{name}.log"
    let_sharing_notice_pass()
    bring_forward("Cover", cover)
    with ThreadPoolExecutor(max_workers=1) as pool:
        task = pool.submit(probe, name, PROBE_SAMPLES="2")
        wait_for(
            lambda: task.done() or (log.exists() and "sample 0:" in log.read_text()), "first sample"
        )
        bring_forward("Target", target)
        output = task.result()
    for index, pid in enumerate((cover, target)):
        line = next(s for s in output.splitlines() if s.startswith(f"sample {index}:"))
        assert f"lsappinfo=Some({pid}) GetFrontProcess=Some({pid})" in line, line
        # A floating panel can stack above the key window without owning focus.
        if accessibility:
            assert f"AX=Some({pid})" in line and f"focused_pid=Some({pid})" in line, line
        else:
            assert "focused_pid=None" in line, line


class Results:
    def __init__(self) -> None:
        self.results: dict[str, str] = {}

    def record(self, name: str, status: str) -> None:
        print(f"{name}: {status}", flush=True)
        self.results[name] = status
        (EVIDENCE / "results.json").write_text(json.dumps(self.results, indent=2))

    def check(self, name: str, test: Callable[[], Any], missing: str = "") -> None:
        if missing:
            self.record(name, f"BLOCKED {missing}")
            return
        try:
            test()
        except Exception as error:
            (EVIDENCE / f"{name}.error").write_text(traceback.format_exc())
            self.record(name, f"FAIL {str(error)[:300]}")
        else:
            self.record(name, "PASS")


def probes(report: Results, target: int, missing: set[str]) -> None:
    window = next(w for w in sample()["windows"] if w["pid"] == target and w["layer"] == 0)
    env = {
        "SKY_CUA_AX_PROBE_APPS": window["owner"],
        "SKY_CUA_AX_PROBE_PID": str(target),
        "SKY_CUA_MACOS_CAPTURE_PROBE_DIR": str(EVIDENCE / "captures"),
    }

    def run(name: str, expected: str) -> None:
        output = probe(name, **env)
        assert re.search(expected, output), f"Missing fixture evidence for {name}"
        if name == "capture_window_and_display":
            for kind in ("window", "display"):
                for index in range(3):
                    path = EVIDENCE / "captures" / f"probe-{kind}-{index}.webp"
                    assert path.stat().st_size > 0, path

    report.check("enumerate_displays", lambda: run("enumerate_displays", "cg_id=Ok"))
    report.check("enumerate_windows", lambda: run("enumerate_windows", rf"pid={target}\s"))
    for name, expected in {
        "ax_read_trees": r"\[repeat\] window \d+ correlation=Exact elements=(?:[2-9]|\d\d+) truncated=false timed_out=false",
        "ax_dump_window_candidates": 'title=Some\\("Target 0"\\)',
        "ax_walk_pid": rf"pid {target} \[repeat\] emitted=[1-9]\d* .*timed_out=false",
        "ax_batch_cost": "action_names: .* per element",
        "capture_window_and_display": r"window target: \d+ .*'(?:Target|Sibling) 0'",
        "missing_window_is_geometry_missing": "macOS window 4294967294 ",
    }.items():
        grant = "accessibility" if name.startswith("ax_") else "screen_capture"
        report.check(
            name,
            lambda name=name, expected=expected: run(name, expected),
            grant if grant in missing else "",
        )

    with fixture("Cover") as cover:
        report.check(
            "front_process_tracks_without_run_loop",
            lambda: front_process(target, cover, accessibility="accessibility" not in missing),
        )


class Point(ctypes.Structure):
    _fields_ = (("x", ctypes.c_double), ("y", ctypes.c_double))


@contextmanager
def held(control: str, *point: float) -> Iterator[None]:
    """Hold Shift, or the left button at a point, as physical input."""
    cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    for name in ("CGEventCreateKeyboardEvent", "CGEventCreateMouseEvent"):
        getattr(cg, name).restype = ctypes.c_void_p

    def post(down: bool) -> None:
        if control == "shift":
            event = cg.CGEventCreateKeyboardEvent(None, ctypes.c_uint16(56), ctypes.c_bool(down))
        else:
            event = cg.CGEventCreateMouseEvent(None, 1 if down else 2, Point(*point), 0)
        cg.CGEventPost(0, ctypes.c_void_p(event))

    post(True)
    try:
        yield
    finally:
        post(False)


def sampler_tracks_changes() -> None:
    """Hold the long-lived sampler to a fresh process, which has nothing cached."""
    latency: dict[str, list[float]] = {"served": [], "launched": []}

    def timed(name: str, read: Callable[..., dict[str, Any]], *point: float) -> dict[str, Any]:
        started = time.monotonic()
        state = read(*point)
        latency[name].append((time.monotonic() - started) * 1000)
        # System panels come and go between two reads.
        state["windows"] = [w for w in state["windows"] if w["pid"] in (target, cover)]
        return state

    def launch(*point: float) -> dict[str, Any]:
        command = [BUILD / "Fixture", "sample", *map(str, point)]
        return json.loads(subprocess.check_output(command, timeout=4))

    def agree(expected: dict[str, Any], *point: float) -> None:
        reference: dict[str, Any] = {}

        # Settle on fresh processes alone, so the sampler gets one chance to be right.
        def settled() -> bool:
            nonlocal reference
            previous, reference = reference, timed("launched", launch, *point)
            return reference == previous and expected.items() <= reference.items()

        wait_for(settled, f"fresh processes to agree on {expected}")
        state = timed("served", sample, *point)
        assert len(state["windows"]) == 3 and state == reference, (state, reference)

    with fixture("Target") as target, fixture("Cover") as cover:
        child = SAMPLER.child
        assert child
        bounds = next(w for w in launch()["windows"] if w["title"] == "Target 0")["bounds"]
        point = bounds["X"] + bounds["Width"] / 2, bounds["Y"] + bounds["Height"] / 2
        for role, pid in [("Target", target), ("Cover", cover)] * 10:
            command = CONTROL / role
            send_command(command, "normal")
            wait_for(lambda command=command: not command.exists(), f"{role} raised")
            subprocess.check_output([BUILD / "Fixture", "front", str(pid), role], timeout=5)
            agree({"front": pid, "hit": pid}, *point)

        # Suites read a zero here as proof that no input is stuck.
        with held("shift"):
            agree({"modifiers": 1 << 17})
        with held("button", *point):
            agree({"buttons": 1, "pointer": list(point)})
        agree({"modifiers": 0, "buttons": 0})

        subprocess.run([BUILD / "Fixture", "park"], check=True, timeout=5)
        agree({"pointer": [10, 10]})

        displays = launch()["displays"]
        with subprocess.Popen(
            [BUILD / "VirtualDisplay", "1"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        ) as second:
            assert second.stdin and second.stdout
            for action, count in (("attach", displays + 1), ("detach", displays)):
                print(action, file=second.stdin, flush=True)
                assert json.loads(second.stdout.readline()) == {"done": action}
                agree({"displays": count})

        assert SAMPLER.child is child, "the sampler was replaced during the check"
        child.kill()
        agree({"front": cover})
        assert SAMPLER.child is not child
    result = {
        name: {
            "n": len(ms),
            "median_ms": round(statistics.median(ms), 2),
            "max_ms": round(max(ms), 2),
        }
        for name, ms in latency.items()
    }
    (EVIDENCE / "sampler.json").write_text(json.dumps(result, indent=2))
    print("sampler", json.dumps(result), flush=True)
