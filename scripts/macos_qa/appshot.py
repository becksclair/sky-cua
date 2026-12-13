"""Check the dedicated NDJSON capture and action pair against real covered windows."""

import hashlib
import json
import re
import shutil
import socket
import subprocess
import time
from pathlib import Path

from macos_qa.delivery import (
    Payload,
    control,
    coordinates,
    daemon,
    fixture_order,
    save,
    verify_trace,
    window_state,
)
from macos_qa.dialogs import DIALOGS, show
from macos_qa.probes import CONTROL, EVIDENCE, bring_forward, fixture, process, sample, wait_for


def rpc(endpoint: Path, kind: str, **fields: object) -> Payload:
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(12)
        stream.connect(str(endpoint))
        stream.sendall(json.dumps({"type": kind, **fields}).encode() + b"\n")
        return json.loads(stream.makefile().readline())


def capture(endpoint: Path, label: str, pid: int, window: int, **fields: object) -> Payload:
    reply = rpc(endpoint, "appshot_capture", request_id=label, **fields)
    save(label, reply)
    assert reply["type"] == "appshot_capture", reply.get("code")
    result = reply["result"]
    shot = result["appshot"]
    assert result["application"]["pid"] == pid
    assert result["application"]["window_id"] == shot["window_id"] == str(window)
    assert result["capture_scope"] == "window"
    assert result["capture_backend"] == result["image_backend"] == "screen_capture_kit"
    assert result["ax_status"] == shot["semantic_projection"]["accessibility"]
    assert shot["appshot_id"] == result["request_id"] == label
    assert shot["action_snapshot"]["snapshot_id"]
    assert shot["consistency"] == "partial" and shot["coverage"]["pixels_complete"]
    image = result["image"]
    ref = shot["image"]
    path = Path(image["path"])
    assert ref["filename"] == path.name and ref["source"] == "host_private_artifact"
    assert (
        ref["persistence"] == "temporary"
        and 3580 < ref["expires_at_ms"] / 1000 - time.time() <= 3601
    )
    assert path.stat().st_mode & 0o777 == 0o600 and path.parent.stat().st_mode & 0o777 == 0o700
    data = path.read_bytes()
    assert ref["sha256"] == hashlib.sha256(data).hexdigest()
    assert ref["size_bytes"] == image["size_bytes"] == len(data)
    assert ref["mime_type"] == image["mime_type"] == "image/webp" and data[8:12] == b"WEBP"
    info = subprocess.check_output(
        ["sips", "-g", "pixelWidth", "-g", "pixelHeight", path], text=True
    )
    width, height = map(int, re.findall(r"pixel(?:Width|Height): (\d+)", info))
    assert image["dimensions"] == {"width": width, "height": height}
    assert not list(
        (path.parent.parent / "captures").glob(shot["action_snapshot"]["snapshot_id"] + ".*")
    )
    shutil.copyfile(path, EVIDENCE / (label + path.suffix))
    return result


def check_window(endpoint: Path, pid: int, owner: int, sibling: int, cover: int) -> None:
    target = {"pid": pid, "window_id": str(owner)}
    assert "appshot_capture.v1" in rpc(endpoint, "health")["capabilities"]
    for fields in [
        {},
        {"target": target, "frontmost": True},
        {"target": {"pid": pid}},
        {"target": {"window_id": "4294967294"}},
        {"target": {**target, "pid": cover}},
        {"target": {**target, "pid": cover}, "flags": {"include_ax_text": False}},
    ]:
        error = rpc(endpoint, "appshot_capture", request_id="invalid", **fields)
        assert error["type"] == "error" and error["code"] == "InvalidRequest", fields

    before = sample()
    save("appshot-before", before)
    stack = fixture_order(before, cover, sibling, owner)
    assert before["front"] == cover
    start = time.time()
    front = capture(endpoint, "front", cover, stack[0], frontmost=True)
    assert "Count Cover" in front["ax_text"]
    off = capture(endpoint, "pixels", pid, owner, target=target, flags={"include_ax_text": False})
    assert off["ax_status"] == "unavailable" and "ax_text" not in off
    assert not off["appshot"]["semantic_projection"]["elements"]
    result = capture(endpoint, "covered", pid, owner, target=target)
    shot = result["appshot"]
    assert result["ax_status"] == "available" and "Owner" in result["ax_text"]
    assert "Sibling" not in result["ax_text"] and "Cover" not in result["ax_text"]
    assert "WindowCapturedInPlace" in {d["code"] for d in result["diagnostics"]}
    button = control(shot["semantic_projection"], "button", "Owner")
    frame, size = shot["bounds"], result["image"]["dimensions"]
    assert frame["width"] == 545 and size["width"] == 380
    assert button["bounds"]["space"] == "stream_pixels"
    (x, y), pixels = coordinates(frame, button["bounds"], size["width"], size["height"])
    assert abs(x - frame["x"] - 140) < 3 and abs(frame["y"] + frame["height"] - y - 57) < 3
    assert sample(x, y)["hit"] == cover
    bounds = window_state(before, sibling)["bounds"]
    assert bounds["X"] <= x < bounds["X"] + bounds["Width"]
    assert bounds["Y"] <= y < bounds["Y"] + bounds["Height"]
    # Blue owner behind a green sibling and a separate app. Probe above the button.
    rgb = json.loads(
        subprocess.check_output(
            [
                DIALOGS,
                "pixel",
                result["image"]["path"],
                str(int(pixels["x"])),
                str(int(pixels["y"]) - 40),
            ]
        )
    )
    save("marker", {"pixel": pixels, "rgb": rgb})
    assert rgb[2] > max(rgb[:2]) + 100
    action = {
        "action": "click",
        "element_index": button["element_index"],
        "arguments": {},
        "appshot_id": shot["appshot_id"],
        "snapshot_id": shot["action_snapshot"]["snapshot_id"],
    }
    events = EVIDENCE / "appshot-events.log"
    assert not events.read_text().strip()
    outcome = rpc(endpoint, "execute_action", request=action)["outcome"]
    returned = time.time()
    save("appshot-action", outcome)
    assert outcome["success"], outcome["code"]
    wait_for(lambda: events.read_text().splitlines() == ["Owner"], "one Owner press", 3)
    settling = time.time()
    time.sleep(0.5)
    after = sample(x, y)
    save("appshot-after", after)
    assert after["front"] == after["hit"] == cover and after["pointer"] == before["pointer"]
    assert fixture_order(after, cover, sibling, owner) == stack
    for key in (sibling, stack[0]):
        assert window_state(before, key) == window_state(after, key)
    log = (EVIDENCE / "Cover.log").read_text()
    assert '"down"' not in log and '"changed"' not in log
    trace = [json.loads(line) for line in log.splitlines() if '"order"' in line]
    during = [tick for tick in trace if tick["time"] >= start]
    verify_trace(during, stack, before["pointer"], returned=returned, settling=settling + 0.35)
    assert all(tick["buttons"] == 0 for tick in during)
    assert events.read_text().splitlines() == ["Owner"]

    show("sheet")
    axes = subprocess.check_output([DIALOGS, "inspect", str(pid)], text=True, timeout=5)
    assert "AXFocusedWindow AXSheet " in axes
    stale = rpc(endpoint, "execute_action", request=action)["outcome"]
    save("appshot-stale", stale)
    assert not stale["success"] and stale["code"] == "SnapshotStale"
    time.sleep(0.5)
    assert events.read_text().splitlines() == ["Owner"]
    assert "AXFocusedWindow AXSheet " in subprocess.check_output(
        [DIALOGS, "inspect", str(pid)], text=True, timeout=5
    )
    print(
        f"appshot owner={owner}, marker={rgb}, order={stack}, {len(during)} samples, one Owner press, stale sheet rejected",
        flush=True,
    )


def exercise(endpoint: Path) -> None:
    with process("appshot-events", [str(DIALOGS), str(CONTROL / "dialog")]) as pid:
        wait_for(lambda: sample()["front"] == pid, "dialog fixture")
        show("cover-owner")
        windows = {w["title"]: w["id"] for w in sample()["windows"] if w["pid"] == pid}
        with fixture("Cover", "partial", str(pid)) as cover:
            bring_forward("Cover", cover, "full")
            check_window(endpoint, pid, windows["Owner"], windows["Sibling"], cover)


def appshot() -> None:
    with daemon(model_width=380) as desktop:
        exercise(Path(desktop.env["SKY_CUA_SERVICE_SOCKET_PATH"]))
