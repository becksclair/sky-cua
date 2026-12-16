"""Encoded preview changes against an independent one-shot capture in Sky Box."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import threading
from contextlib import ExitStack

from macos_qa.overlay import lines
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, probe, process, wait_for

STAGE = str(BUILD / "RegionStage")


def sample_gpu(stop: threading.Event) -> None:
    """Whole-guest GPU load, when the virtual GPU publishes any."""
    with (EVIDENCE / "gpu.jsonl").open("w") as out:
        while not stop.wait(0.5):
            text = subprocess.check_output(
                ["/usr/sbin/ioreg", "-r", "-d1", "-w0", "-c", "IOAccelerator"], text=True
            )
            load = [int(n) for n in re.findall(r'"Device Utilization %"=(\d+)', text)]
            out.write(json.dumps({"load": load}) + "\n")


def preview_regions() -> None:
    command = CONTROL / "region-stage"
    log = EVIDENCE / "stage.log"
    print(subprocess.check_output(["sw_vers"], text=True), flush=True)
    with (BUILD / "probes.tar.zst").open("rb") as archive:
        print("archive", hashlib.file_digest(archive, "sha256").hexdigest(), flush=True)
    print(subprocess.check_output([str(BUILD / "RegionTransfer")], text=True), flush=True)
    with ExitStack() as stack:
        pid = stack.enter_context(process("stage", [STAGE, "stage", str(command)]))
        wait_for(lambda: bool(lines(log)), "region stage")
        created = lines(log)[0]
        assert created["pid"] == pid
        print("stage", created, flush=True)
        stack.enter_context(process("cover", [STAGE, "cover"]))
        wait_for(lambda: bool(lines(EVIDENCE / "cover.log")), "cover")
        stop = threading.Event()
        gpu = threading.Thread(target=sample_gpu, args=(stop,))
        gpu.start()
        try:
            output = probe(
                "preview_regions",
                PREVIEW_WINDOW=str(created["window"]),
                PREVIEW_PID=str(pid),
                PREVIEW_WITHDRAW=str(command),
                PREVIEW_EVIDENCE=str(EVIDENCE),
            )
        finally:
            stop.set()
            gpu.join()
        for line in output.splitlines():
            if line.startswith("regions "):
                print(line, flush=True)
