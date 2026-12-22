#!/usr/bin/env python3
"""Run the `exclusion` suite and judge it with a recording of the guest's display.

Usage: record_exclusion.py ARCHIVE OUTPUT

Sky Box does not serve the display of its guests. This starts one more guest from the same
image, reads its display from the host and deletes the guest. OUTPUT/verdict.json holds the
result, and the exit status is zero only if it passed.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import time
import tomllib
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

from macos_qa.approve_in_guest import SERVICES, TART, approve  # noqa: E402
from macos_qa.run_wave import host_conditions  # noqa: E402

RUN_ID = uuid.uuid4().hex
REMOTE = f"/Users/admin/sky-box/{RUN_ID}"
PYTHON = f"SKY_BOX=1 SKY_BOX_RUN_ID={RUN_ID} target/macos-qa/bin/python3.12 -B"
INSTALL = """
import shutil, sys
sys.path.insert(0, "scripts")
from macos_qa import app_launch
app_launch.CONTROL.mkdir(mode=0o700)
app_launch.install()
shutil.rmtree(app_launch.CONTROL)
"""
# The guest picks its own mode and ignores the size that Tart asks for. The low resolution
# option lists the Retina modes as well.
SET_DISPLAY = """
import ctypes
from ctypes import c_long, c_size_t, c_uint32, c_void_p as ref

frameworks = "/System/Library/Frameworks/{0}.framework/{0}"
cg, cf = (ctypes.CDLL(frameworks.format(n)) for n in ("CoreGraphics", "CoreFoundation"))
cf.CFDictionaryCreate.restype = cf.CFArrayGetValueAtIndex.restype = ref
cf.CFDictionaryCreate.argtypes = [ref, ref, ref, c_long, ref, ref]
cf.CFArrayGetCount.argtypes, cf.CFArrayGetCount.restype = [ref], c_long
cf.CFArrayGetValueAtIndex.argtypes = [ref, c_long]
cg.CGDisplayCopyAllDisplayModes.argtypes = [c_uint32, ref]
cg.CGDisplayCopyAllDisplayModes.restype = cg.CGDisplayCopyDisplayMode.restype = ref
cg.CGConfigureDisplayWithDisplayMode.argtypes = [ref, c_uint32, ref, ref]
cg.CGCompleteDisplayConfiguration.argtypes = [ref, c_uint32]
sizes = [getattr(cg, "CGDisplayModeGet" + n) for n in ("Width", "Height", "PixelWidth")]
for size in sizes:
    size.argtypes, size.restype = [ref], c_size_t

key = ref.in_dll(cg, "kCGDisplayShowDuplicateLowResolutionModes")
yes = ref.in_dll(cf, "kCFBooleanTrue")
options = cf.CFDictionaryCreate(None, ctypes.byref(key), ctypes.byref(yes), 1, None, None)
display = cg.CGMainDisplayID()
listed = cg.CGDisplayCopyAllDisplayModes(display, options)
modes = [cf.CFArrayGetValueAtIndex(listed, i) for i in range(cf.CFArrayGetCount(listed))]
wanted = (1440, 900, 2880)
mode = next(m for m in modes if tuple(size(m) for size in sizes) == wanted)
change = ref()
assert not cg.CGBeginDisplayConfiguration(ctypes.byref(change))
assert not cg.CGConfigureDisplayWithDisplayMode(change, display, mode, None)
assert not cg.CGCompleteDisplayConfiguration(change, 1)  # kCGConfigureForSession
current = cg.CGDisplayCopyDisplayMode(display)
assert tuple(size(current) for size in sizes) == wanted
"""


def in_guest(guest: str, script: str, log: Path, *, timeout: int) -> None:
    command = [TART, "exec", guest, "/bin/bash", "-ec", f"mkdir -p {REMOTE}; cd {REMOTE}; {script}"]
    with log.open("ab") as out:
        subprocess.run(command, check=True, stdout=out, stderr=out, timeout=timeout)


def wait_until_ready(guest: str, runner: subprocess.Popen[bytes]) -> None:
    deadline = time.monotonic() + 180
    ready = [TART, "exec", guest, "/usr/bin/pgrep", "-x", "Dock"]
    while True:
        if runner.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError("the guest did not start")
        try:
            if subprocess.run(ready, capture_output=True, timeout=5).returncode == 0:
                return
        except subprocess.TimeoutExpired:
            pass
        time.sleep(1)


def record(guest: str, output: Path, display: Path) -> None:
    log = output / "suite.log"
    in_guest(guest, "tar -xf '/Volumes/My Shared Files/stage/stage.tar'", log, timeout=120)
    in_guest(guest, f"{PYTHON} -c '{INSTALL}'", log, timeout=180)
    in_guest(guest, f"{PYTHON} -c '{SET_DISPLAY}'", log, timeout=60)
    for grant in SERVICES:
        approve(guest, grant)

    scanout = [sys.executable, "-B", str(ROOT / "scripts/macos_qa/scanout.py")]
    rows = output / "scanout.jsonl"
    recorder = subprocess.Popen([*scanout, "record", str(display), str(rows)])
    try:
        in_guest(guest, f"{PYTHON} scripts/macos_desktop_smoke.py exclusion", log, timeout=600)
    finally:
        recorder.terminate()
        recorder.wait()
    report = output / "exclusion.json"
    show = [TART, "exec", guest, "/bin/cat", f"{REMOTE}/evidence/exclusion.json"]
    report.write_bytes(subprocess.check_output(show, timeout=60))
    with (output / "verdict.json").open("wb") as verdict:
        subprocess.run([*scanout, "verify", str(report), str(rows)], check=True, stdout=verdict)


def main(archive: Path, output: Path) -> None:
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    image = host_conditions()["guest_image"]
    if not image:
        raise SystemExit("cannot find the guest image of Sky Box")
    output.mkdir(parents=True, mode=0o700)
    env = {**os.environ, "MACOS_QA_SUITE": "exclusion", "MACOS_QA_ARCHIVE": str(archive)}
    subprocess.run(["bash", "scripts/macos_qa/build.sh"], cwd=ROOT, env=env, check=True)

    stage = output / "stage"
    stage.mkdir()
    paths = tomllib.loads((ROOT / ".sky-box.toml").read_text())["stage"]
    subprocess.run(["tar", "-cf", str(stage / "stage.tar"), *paths], cwd=ROOT, check=True)

    guest = f"sky-cua-exclusion-{RUN_ID}"
    display = output / "display"  # It holds the password of the display. Never keep it.
    runner = None
    try:
        subprocess.run([TART, "clone", image, guest, "--prune-limit", "0"], check=True)
        size = ["--cpu", "4", "--memory", "8192", "--display", "1440x900"]
        subprocess.run([TART, "set", guest, *size], check=True)
        with display.open("wb") as address:
            command = [TART, "run", "--vnc-experimental", "--no-graphics", "--no-clipboard"]
            command += [f"--dir=stage:{stage}:ro", guest]
            runner = subprocess.Popen(command, stdout=address, stderr=address)
        wait_until_ready(guest, runner)
        record(guest, output, display)
    finally:
        display.unlink(missing_ok=True)
        if runner:
            subprocess.run([TART, "stop", guest, "--timeout", "5"], check=False)
            runner.wait()
        subprocess.run([TART, "delete", guest], check=False)
        shutil.rmtree(stage)
    print(json.dumps({"verdict": str(output / "verdict.json")}))


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
