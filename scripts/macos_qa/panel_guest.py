"""Run panel_recovery.py in a Sky Box guest, as an operator would.

One guest display covers the primary, move and fullscreen phases. A virtual
second display then exercises the rest. That tests the check itself. Only real
outputs can show how panels behave on them.
"""

from __future__ import annotations

import hashlib
import json
import os
import signal
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path
from typing import Any

from macos_qa.panel_recovery import MEASURED, Child, Unavailable
from macos_qa.probes import BUILD, EVIDENCE, ROOT, wait_for

TOOLS = BUILD / "panel-recovery"
HOST = TOOLS / "sky-cua-overlay-host"
COMMAND = [sys.executable, "-B", "-m", "macos_qa.panel_recovery"]
ENVIRONMENT = {**os.environ, "PYTHONPATH": str(ROOT / "scripts")}
# On the ordinary guest display. A missing display must never read as a pass.
ALONE = {"primary": "pass", "move": "pass", "fullscreen": "pass", "external": "unavailable"}
PAIRED = ("primary", "external", "straddle", "move", "fullscreen-primary", "fullscreen-external")
FOLDERS = {1: "virtual-1x", 2: "virtual-2x"}


def select(only: list[str] | None) -> list[str]:
    """Every phase, or those whose names contain one of `only`."""
    names = [*ALONE, *(f"{f}/{name}" for f in FOLDERS.values() for name in (*PAIRED, "reconnect"))]
    if not only:
        return names
    unknown = [part for part in only if not any(part in name for name in names)]
    if unknown:
        raise ValueError(f"no phase matches {unknown}. Phases: {names}")
    return [name for name in names if any(part in name for part in only)]


def layout() -> dict[str, Any]:
    command = [*COMMAND, "displays", "--tools", str(TOOLS)]
    return json.loads(subprocess.check_output(command, env=ENVIRONMENT, timeout=20))


def virtual_layout(scale: int) -> dict[str, Any]:
    """Confirm the guest's backing scale and origin independently of VirtualDisplay."""
    current = layout()
    screens = current["displays"]
    other = next((screen for screen in screens if not screen["main"]), None)
    if (
        len(screens) != 2
        or not other
        or other["bounds"] != [-1600, 0, 1600, 1000]
        or other["scale"] != scale
    ):
        raise Unavailable(f"expected a {scale}x virtual display to the left, got {screens}")
    return current


def start(name: str, *more: str) -> subprocess.Popen[str]:
    output = EVIDENCE / name
    output.parent.mkdir(exist_ok=True)
    command = [*COMMAND, "run", "--tools", str(TOOLS), "--output", str(output), *more]
    print(f"== {name}", flush=True)
    return subprocess.Popen(command, env=ENVIRONMENT, stdout=subprocess.PIPE, text=True)


def finish(
    name: str, process: subprocess.Popen[str], heard: Callable[[str], None] = lambda _: None
) -> str:
    assert process.stdout
    try:
        for line in process.stdout:
            print(line, end="", flush=True)
            heard(line)
        process.wait(timeout=20)
    finally:
        # A phase must never run on beside the next one.
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=30)
    report = EVIDENCE / name / "report.json"
    return json.loads(report.read_text())["verdict"] if report.exists() else "no report"


def phase(name: str, *more: str) -> str:
    kind, _, on = name.split("/")[-1].partition("-")
    digest = hashlib.sha256(HOST.read_bytes()).hexdigest()
    options = ["--phase", kind, "--overlay-host", str(HOST), "--overlay-sha256", digest]
    options += ["--on", on] if on else []
    return finish(name, start(name, *options, *more))


def reconnect(scale: int, second: Child) -> dict[str, str]:
    """Detaches and reattaches the display while `observe` watches the same host."""
    folder = FOLDERS[scale]
    name, watcher = f"{folder}/reconnect", f"{folder}/observe"
    digest = hashlib.sha256(HOST.read_bytes()).hexdigest()
    observers: list[subprocess.Popen[str]] = []

    def heard(line: str) -> None:
        if line.startswith('{"host_pid"'):
            ids = json.loads(line)
            options = ["--host-pid", str(ids["host_pid"])]
            options += ["--target-window", str(ids["target_window"]), "--seconds", "60"]
            observers.append(start(watcher, "--phase", "observe", *options))
            # It samples before it says so. Anything else leaves no passing report.
            out = observers[0].stdout
            print(out.readline() if out else "", end="", flush=True)
        elif line.startswith("ACTION: "):
            second.ask("attach" if "reattach" in line else "detach")
        elif "reconnect: after reattach" in line:
            # The phase goes on to hide its target, which is no recovery.
            observers[0].send_signal(signal.SIGINT)

    options = ["--phase", "reconnect", "--overlay-host", str(HOST), "--overlay-sha256", digest]
    results = {watcher: "not started"}
    try:
        results[name] = finish(name, start(name, *options, "--external-scale", str(scale)), heard)
    finally:
        if observers:
            observers[0].send_signal(signal.SIGINT)
            results[watcher] = finish(watcher, observers[0])
    return results


def verify_guest(only: list[str] | None = None) -> None:
    """Runs the selected phases, and fails unless each has its expected verdict."""
    selected = select(only)
    results: dict[str, Any] = {"layout": layout()}
    for name in (name for name in selected if name in ALONE):
        results[name] = phase(name, *(["--pixels"] if name == "primary" else []))

    for scale, folder in FOLDERS.items():
        names = [name for name in selected if name.startswith(f"{folder}/")]
        if not names:
            continue
        second = Child([str(TOOLS / "VirtualDisplay"), str(scale)], EVIDENCE / f"{folder}.log")
        try:
            second.ask("attach")
            wait_for(lambda: len(layout()["displays"]) == 2, "the virtual display")
            results[f"{folder} layout"] = virtual_layout(scale)
            for name in names:
                if name.endswith("/reconnect"):
                    results.update(reconnect(scale, second))
                    results[f"{folder} restored"] = virtual_layout(scale)
                else:
                    pixels = ["--pixels"] if name.split("/")[-1] in MEASURED else []
                    results[name] = phase(name, "--external-scale", str(scale), *pixels)
        except (Unavailable, TimeoutError) as error:
            results[folder] = f"unavailable: {error}"
        finally:
            second.close()
    Path(EVIDENCE / "panel-recovery.json").write_text(json.dumps(results, indent=2))
    print(json.dumps(results, indent=2), flush=True)
    wrong = {
        name: verdict
        for name, verdict in results.items()
        if isinstance(verdict, str) and verdict != ALONE.get(name, "pass")
    }
    if wrong:
        sys.exit(f"Unexpected: {wrong}")
