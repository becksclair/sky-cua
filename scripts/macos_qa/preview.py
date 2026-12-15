"""Exact-window preview, fault controls and long-lived action authority in Sky Box."""

from __future__ import annotations

import base64
import hashlib
import json
import os
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path

from macos_qa.overlay import HOST, command, lines, request, show
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, probe, process, wait_for
from macos_qa.scanout import CURSOR, measure, shown

STAGE = str(BUILD / "ExclusionFixture")


def witness(name: str) -> None:
    """Positive control. The desktop really shows the glyph and blue cover."""
    image = EVIDENCE / f"{name}.png"
    crop = json.loads(subprocess.check_output([STAGE, "crop", image, "preview"], timeout=5))
    result = measure(base64.b64decode(crop["rgb"]))
    print(name, result, crop["cover"], flush=True)
    red, green, blue = crop["cover"]
    assert blue > green > red and shown(result) and result["tick"] is not None, result


def preview() -> None:
    socket = Path("/tmp") / f"sky-preview-{os.getpid()}.sock"
    withdraw = CONTROL / "withdraw-stage"
    log = EVIDENCE / "stage.log"
    print(subprocess.check_output(["sw_vers"], text=True), flush=True)
    with (BUILD / "probes.tar.zst").open("rb") as archive:
        print("archive", hashlib.file_digest(archive, "sha256").hexdigest(), flush=True)
    with ExitStack() as stack:
        pid = stack.enter_context(process("stage", [STAGE, "stage", str(withdraw)]))
        wait_for(lambda: bool(lines(log)), "independent 20 Hz marker")
        created = lines(log)[0]
        assert created["pid"] == pid
        print("stage", created, flush=True)
        stack.enter_context(
            process("cover", [str(BUILD / "OverlayFixture"), "Cover", str(CONTROL)])
        )
        wait_for(lambda: bool(lines(EVIDENCE / "cover.log")), "cover")
        command("Cover", "aside")
        command("Cover", "front")
        # Make the real agent panel visible to display captures even on macOS 27.
        env = dict(os.environ, SKY_CUA_OVERLAY_CAPTURE_EXCLUSION="off")
        stack.enter_context(
            process("cursor", [str(BUILD / HOST), "serve", "--socket", str(socket)], env=env)
        )
        wait_for(socket.is_socket, "overlay")
        assert not request(socket, {"kind": "ping"})["capabilities"]["capture_exclusion"]
        show(socket, created["window"], CURSOR[0], y=650)
        time.sleep(1)
        scope = {"PREVIEW_WINDOW": str(created["window"]), "PREVIEW_PID": str(pid)}
        probe(
            "preview_scope", PREVIEW_WITHDRAW=str(withdraw), PREVIEW_EVIDENCE=str(EVIDENCE), **scope
        )
        for sample in (1, 30, 60):
            witness(f"sample-{sample}")
        probe("preview_authority", PREVIEW_WITHDRAW=str(withdraw), **scope)
        assert sum(row.get("pressed", False) for row in lines(log)) == 1
