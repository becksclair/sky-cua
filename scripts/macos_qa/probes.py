"""Run macOS desktop probes in the disposable Sky Box guest only."""

from __future__ import annotations

import json
import os
import plistlib
import re
import shutil
import subprocess
import time
import traceback
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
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


def sample(*point: float) -> dict[str, Any]:
    return json.loads(
        subprocess.check_output([BUILD / "Fixture", "sample", *map(str, point)], timeout=4)
    )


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
    command.write_text(level)
    wait_for(lambda: not command.exists(), f"{role} did not consume {level}")
    if sample()["front"] != pid:
        subprocess.run([BUILD / "Fixture", "front", str(pid), role], check=True, timeout=5)
    try:
        wait_for(lambda: sample()["front"] == pid, f"{role} not active", 3)
    except TimeoutError:
        (EVIDENCE / f"{role}-focus.json").write_text(json.dumps(sample(), indent=2))
        raise


def probe(name: str, **env: str) -> str:
    path = EVIDENCE / f"live_{name}.log"
    with path.open("w") as log:
        subprocess.run(
            [
                BUILD / "cargo-nextest",
                "nextest",
                "run",
                "--archive-file",
                BUILD / "probes.tar.zst",
                "--workspace-remap",
                ROOT,
                "--run-ignored",
                "only",
                "--no-capture",
                f"live_{name}",
            ],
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
    assert f"::live_{name} ... ok" in output and "1 test run: 1 passed" in output, (
        f"Probe did not run: {name}"
    )
    return output


def front_process(target: int, cover: int, *, accessibility: bool) -> None:
    name = "front_process_tracks_without_run_loop"
    log = EVIDENCE / f"live_{name}.log"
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
