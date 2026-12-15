"""One-driver AppShot check on a 1x display left of a 2x primary.

With the installed service already running, from the checkout:
PYTHONPATH=scripts python3 -m macos_qa.signed_observation \
    --client "$HOME/.local/bin/sky-cua-client" --output "$PRIVATE_NEW_DIR"

Sky Box rehearses the same sheet on its primary via just verify-macos-smokes signed-observation.
Only the hardware entry point can establish mixed-scale negative-origin evidence.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import time
from contextlib import ExitStack, closing
from pathlib import Path

from _mcp_stdio import McpClient
from _plugin_bundle import DARWIN_ARM64, DARWIN_SERVICE
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.delivery import REQUESTS, Payload, coordinates
from macos_qa.overlay import lines
from macos_qa.packaging import executable, service_pid
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, ROOT, process, wait_for


def state(control: Path, role: str, command: str = "read") -> Payload:
    result = control / f"{role}.json"
    result.unlink(missing_ok=True)
    tmp = control / "request"
    tmp.write_text(command)
    tmp.replace(control / role)
    wait_for(result.is_file, f"{role} {command}", 5)
    return json.loads(result.read_text())


def verify_target(fixture: Payload, shot: Payload) -> None:
    assert shot["focused_app"]["pid"] == fixture["pid"]
    assert shot["window_id"] == str(fixture["Owner"]["id"])
    assert shot["capture_scope"] == "window"


def projection(
    fixture: Payload, shot: Payload, image: Payload
) -> tuple[tuple[float, float], Payload]:
    owner = fixture["Owner"]
    assert shot["image_backend"] == "screen_capture_kit"
    assert shot["display"]["display_id"] == str(fixture["display"]["id"])
    assert shot["coverage"]["pixels_complete"] and shot["accessibility"] == "available"
    # The entire sheet is inside its owner. Only the owner's left edge clips.
    x, y, w, h = owner["frame"]
    left = max(x, fixture["display"]["frame"][0])
    crop = shot["bounds"]
    assert crop == {
        "space": "desktop_logical",
        "x": left,
        "y": y,
        "width": w + x - left,
        "height": h,
    }
    width, height = image["width"], image["height"]
    scale = width / crop["width"]
    assert 0 < scale < 1 and abs(height - h * scale) <= 1

    # AppKit may return only the named AXUnknown wrapper before the deadline.
    # A complete walk also sees its AXButton child at the same bounds.
    matches = [e for e in shot["elements"] if e.get("name") == "Count Observation"]
    assert matches
    rect = matches[0]["bounds"]
    assert all(e["bounds"] == rect for e in matches)
    if shot["coverage"]["semantics_complete"]:
        assert any(e["role"] == "button" for e in matches)
    assert rect["space"] == "stream_pixels"
    edges = [rect["x"], rect["y"], rect["x"] + rect["width"], rect["y"] + rect["height"]]
    assert all(abs(a - b) <= 3 for a, b in zip(edges, image["marker"], strict=True)), edges
    point, pixels = coordinates(crop, rect, width, height)
    bx, by, bw, bh = fixture["button"]
    assert abs(point[0] - bx - bw / 2) <= 2 and abs(point[1] - by - bh / 2) <= 2
    return point, pixels


def observe(
    client: McpClient,
    binary: Path,
    output: Path,
    fixture: Payload,
    label: str,
    *,
    slow: Path | None = None,
) -> Payload:
    args = {"surface": "desktop", "window_id": str(fixture["Owner"]["id"]), "pid": fixture["pid"]}
    if slow:
        (slow / "observation-armed").touch()
    started = time.monotonic()
    response = client.tools_call(next(REQUESTS), "observe", args)
    elapsed = time.monotonic() - started
    if slow:
        assert (slow / "observation-waiting").is_file()
        assert not (slow / "observation-answered").exists(), "AX getter already returned"
    shot = grouped_structured_result(response)
    assert not response.get("isError"), shot.get("code")
    verify_target(fixture, shot)
    text = "\n".join(b["text"] for b in response["content"] if b["type"] == "text")
    [inline] = [b for b in response["content"] if b["type"] == "image"]
    data = base64.b64decode(inline["data"], validate=True)
    assert hashlib.sha256(data).hexdigest() == shot["image"]["sha256"]
    path = output / Path(shot["image"]["filename"]).name
    path.write_bytes(data)
    image = json.loads(subprocess.check_output([binary, "pixels", path], timeout=10))
    record = {"fixture": fixture, "shot": shot, "text": text, "image": image, "elapsed_s": elapsed}
    (output / f"{label}.json").write_text(json.dumps(record, indent=2))
    point, pixels = projection(fixture, shot, image)
    if slow:
        codes = {entry["code"] for entry in shot["diagnostics"]}
        assert "AccessibilityTreeTimedOut" in codes and "AccessibilityTreeTruncated" not in codes
        assert not shot["coverage"]["semantics_complete"] and "Count Observation" in text
        assert "Accessibility timed out" in text and "partial" in text
    else:
        assert shot["coverage"]["semantics_complete"]
    return {
        "point": point,
        "action": dict(operation="click", **appshot_action_fences(shot), **pixels),
    }


def run(client: McpClient, binary: Path, control: Path, output: Path, mode: str) -> None:
    with ExitStack() as stack:
        pids = {}
        for role in ("Cover", "Observation"):
            pids[role] = stack.enter_context(
                process(role, [str(binary), role, str(control), mode], output=output)
            )
            state(control, role)

        def sample(label: str, count: int) -> Payload:
            target = state(control, "Observation")
            cover = state(control, "Cover")
            (output / f"{label}.json").write_text(json.dumps([target, cover], indent=2))
            assert target["pid"] == pids["Observation"] and cover["pid"] == pids["Cover"]
            assert target["active"] and target["attached"] and target["uncovered"]
            assert not target["buttons"]
            assert target["key"] == target["Observation"]["id"]
            assert target["Observation"]["count"] == count
            for window in (target["Owner"], target["Sibling"], cover["Cover"]):
                assert window["visible"] and window["count"] == 0
            assert target["Observation"]["visible"]
            assert target["Observation"]["scale"] == target["display"]["scale"]
            if mode == "hardware":
                assert target["primary"]["scale"] == 2 and target["display"]["scale"] == 1
                assert target["display"]["frame"][0] < 0
            return target

        time.sleep(0.55)  # AppKit sheet presentation
        initial = sample("initial", 0)
        assert initial["Owner"]["frame"][0] == initial["display"]["frame"][0] - 60
        partial = observe(client, binary, output, initial, "partial", slow=control)
        wait_for((control / "observation-answered").is_file, "delayed AX getter")
        # A blocked run loop can lose key status. Let only the fixture restore
        # its own sheet, then recheck focus and geometry before sending input.
        if not state(control, "Observation")["active"]:
            state(control, "Observation", "focus")
            wait_for(lambda: state(control, "Observation")["active"], "sheet focus", 3)
        before = sample("before", 0)
        assert before["button"] == initial["button"] and before["Owner"] == initial["Owner"]
        assert before["Observation"] == initial["Observation"]
        reply = client.tools_call(next(REQUESTS), "desktop_pointer", partial["action"])
        delivery = grouped_structured_result(reply)
        (output / "delivery.json").write_text(
            json.dumps(dict(**partial, result=delivery), indent=2)
        )
        assert not reply.get("isError") and delivery["success"], delivery.get("code")
        wait_for(
            lambda: state(control, "Observation")["Observation"]["count"] == 1, "sheet click", 3
        )
        after = sample("after", 1)
        assert "CGEvent click completed" in delivery["message"]
        assert "ProcessTargetedInput" not in {d["code"] for d in delivery["diagnostics"]}
        for actual, expected in zip(after["pointer"], partial["point"], strict=True):
            assert abs(actual - expected) <= 2

        # Use a fresh, unspent pair so the only invalidation is the move.
        pending = observe(client, binary, output, after, "pending")
        state(control, "Observation", "move")
        time.sleep(0.55)
        moved = sample("moved", 1)
        assert moved["Owner"]["frame"][0] == after["Owner"]["frame"][0] + 100
        assert moved["button"][0] == after["button"][0] + 100
        reply = client.tools_call(next(REQUESTS), "desktop_pointer", pending["action"])
        stale = grouped_structured_result(reply)
        (output / "stale.json").write_text(json.dumps(dict(**pending, result=stale), indent=2))
        assert reply.get("isError") and stale.get("code") == "SnapshotStale"
        fresh = observe(client, binary, output, moved, "fresh")
        assert fresh["action"]["snapshot_id"] != pending["action"]["snapshot_id"]
        final = sample("final", 1)
        assert final["pointer"] == moved["pointer"]
        events = lines(output / "Observation.log") + lines(output / "Cover.log")
        assert [e["changed"] for e in events if "changed" in e] == ["Observation"]
        [down] = [e for e in events if "down" in e]
        assert down["down"] == "Observation"
        assert all(abs(a - b) <= 2 for a, b in zip(down["point"], partial["point"], strict=True))
        print(
            f"{mode}: one sheet click at {down['point']}, no peer changes, stale move refused, fresh projection checked",
            flush=True,
        )


def check(
    launcher: Path, binary: Path, control: Path, output: Path, env: dict[str, str], mode: str
) -> None:
    root = Path(env["HOME"]) / ".local/share/sky-cua"
    runtime = root / "bin/runtimes" / DARWIN_ARM64
    endpoint = Path(env["SKY_CUA_SERVICE_SOCKET_PATH"])
    peer = service_pid(endpoint)
    assert launcher.resolve() == root / "bin/sky-cua-client"
    assert executable(peer) == runtime / DARWIN_SERVICE
    manifest = json.loads((root / "RELEASE.json").read_text())
    hashes = {}
    for path in (launcher.resolve(), runtime / "sky-cua-client", runtime / DARWIN_SERVICE):
        key = str(path.relative_to(root))
        hashes[key] = hashlib.sha256(path.read_bytes()).hexdigest()
        assert hashes[key] == manifest["sha256"][key], key
    with closing(
        McpClient([str(launcher), "mcp"], base_env=env, cwd=control, gate_deploy=False)
    ) as client:
        client.initialize()
        assert executable(client.proc.pid) == runtime / "sky-cua-client"
        doctor = grouped_structured_result(client.tools_call(next(REQUESTS), "doctor", {}))
        readiness = doctor["readiness"]
        assert all(
            readiness[k]
            for k in ("can_build_accessibility_tree", "can_capture_screen", "can_send_input")
        )
        assert service_pid(endpoint) == peer
        identity = {
            "mode": mode,
            "client": client.proc.pid,
            "service": peer,
            "sha256": hashes,
            "version": manifest["version"],
        }
        (output / "runtime.json").write_text(json.dumps(identity, indent=2))
        run(client, binary, control, output, mode)
        assert service_pid(endpoint) == peer


def run_guest() -> None:
    from macos_qa.app_launch import LAUNCHER, RUNTIME, SERVICE, environment, install
    from macos_qa.packaging import record_archive

    record_archive()
    install()
    env = dict(
        environment(),
        SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH="306",
        SKY_CUA_MODEL_SUPPORTS_IMAGES="true",
    )
    endpoint = RUNTIME / "service.sock"
    assert not endpoint.exists()
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as pid:
        wait_for(endpoint.is_socket, "guest socket")
        assert service_pid(endpoint) == pid
        check(LAUNCHER, BUILD / "SignedObservation", CONTROL, EVIDENCE, env, "guest")


def main() -> None:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--client", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    output = args.output.resolve()
    if not __debug__ or output.is_relative_to(ROOT):
        parser.error("Use assertions and a new private evidence directory outside this checkout")
    output.mkdir(mode=0o700)
    env = dict(
        os.environ,
        SKY_CUA_REPO_ROOT=str(Path.home() / ".local/share/sky-cua"),
        SKY_CUA_MODEL_SUPPORTS_IMAGES="true",
    )
    cache = Path(env.get("XDG_RUNTIME_DIR", env.get("XDG_CACHE_HOME", Path.home() / ".cache")))
    env.setdefault("SKY_CUA_SERVICE_SOCKET_PATH", str(cache / "sky-cua/service.sock"))
    with tempfile.TemporaryDirectory() as work:
        control = Path(work)
        binary = control / "SignedObservation"
        main_swift = control / "main.swift"
        shutil.copyfile(Path(__file__).with_name("Fixture.swift"), main_swift)
        subprocess.run(
            [
                "xcrun",
                "swiftc",
                "-target",
                "arm64-apple-macosx14.0",
                "-D",
                "SIGNED_OBSERVATION",
                main_swift,
                Path(__file__).with_name("SignedObservation.swift"),
                "-o",
                binary,
            ],
            check=True,
        )
        check(args.client.resolve(), binary, control, output, env, "hardware")


if __name__ == "__main__":
    main()
