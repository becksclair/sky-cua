"""Installed native inter-app drag. Hardware mode requires explicit opt-in."""

from __future__ import annotations

import argparse
import hashlib
import itertools
import json
import os
import plistlib
import shutil
import subprocess
import tempfile
import time
import uuid
from collections import Counter
from collections.abc import Iterator
from contextlib import closing, contextmanager, nullcontext
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    RUNTIME,
    SERVICE,
    environment,
    install,
    installed_client,
    restart_service,
    service_pid,
)
from macos_qa.cancellation import interrupt, response, submit
from macos_qa.cua import start_service
from macos_qa.delivery import Payload, control
from macos_qa.overlay import lines
from macos_qa.packaging import Cell, installed_repl
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, bring_forward, process, sample, wait_for

SOURCE = "DragSource"
DEST = "DragReceiver"
IDS = itertools.count(100)


@contextmanager
def fixture(binary: Path, folder: Path, role: str, token: str, mode: str) -> Iterator[Payload]:
    contents = folder / f"{role}.app/Contents"
    executable = contents / "MacOS" / role
    executable.parent.mkdir(parents=True)
    shutil.copy2(binary, executable)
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
    path = folder / f"{role}.log"
    with (
        path.open("w") as log,
        subprocess.Popen(
            [executable, role, folder, token, mode], stdout=log, stderr=subprocess.STDOUT
        ) as proc,
    ):
        try:
            wait_for(lambda: bool(lines(path)) or proc.poll() is not None, f"{role} ready")
            assert proc.poll() is None, f"{role} refused display configuration or failed to start"
            ready = lines(path)[0]
            assert ready["event"] == "ready"
            if mode != "guest":
                left = (role == SOURCE) != (mode == "to-left")
                assert ready["scale"] == (1 if left else 2) and ready["center_x"] == (
                    -180 if left else 180
                ), ready
            yield {"pid": proc.pid, "window_id": str(ready["window"])}
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()


def command(folder: Path, role: str, value: str) -> None:
    marker = folder / role
    tmp = folder / "command.tmp"
    tmp.write_text(value)
    tmp.replace(marker)
    wait_for(lambda: not marker.exists(), f"{role} {value}", 3)


def call(client: McpClient, tool: str, expected: str | None = None, **args: Any) -> Payload:
    reply = client.tools_call(next(IDS), tool, args)
    result = grouped_structured_result(reply)
    if expected:
        assert reply.get("isError") and result.get("code") == expected, (
            expected,
            result.get("code"),
        )
    else:
        assert not reply.get("isError"), (tool, result.get("code"), result.get("message"))
    return result


def observe(client: McpClient, target: Payload, name: str) -> tuple[Payload, float, float]:
    shot = call(client, "observe", surface="desktop", **target)
    assert shot["window_id"] == target["window_id"] and shot["focused_app"]["pid"] == target["pid"]
    if os.environ.get("SKY_BOX") == "1":
        image = shot["image"]
        path = RUNTIME / "sky-cua/appshots" / image["filename"]
        assert hashlib.sha256(path.read_bytes()).hexdigest() == image["sha256"]
        shutil.copyfile(path, EVIDENCE / path.name)
    b = control(shot, "group", name)["bounds"]
    assert b["space"] == "stream_pixels"
    return (
        {**target, **appshot_action_fences(shot)},
        b["x"] + b["width"] / 2,
        b["y"] + b["height"] / 2,
    )


def pair(client: McpClient, src: Payload, dst: Payload, zone: str = "Accept") -> Payload:
    a, x, y = observe(client, src, "Source")
    b, u, v = observe(client, dst, zone)
    return dict(operation="drag_between", **a, from_x=x, from_y=y, destination=b, to_x=u, to_y=v)


def javascript(cell: Cell, src: Payload, dst: Payload) -> Payload:
    return cell(
        "Transfer a disposable token",
        f"""
    {{
        const {{sky}} = await import('@heliasar/sky-cua');
        async function endpoint(target, name) {{
          const shot = await sky.get_app_state({{request_id:name,target}});
          const matches = shot.appshot.semantic_projection.elements.filter(e=>e.name===name);
          if(matches.length!==1 || matches[0].bounds.space!=='stream_pixels') throw Error('ambiguous control');
          const b=matches[0].bounds;
          return [shot.observation,b.x+b.width/2,b.y+b.height/2];
        }}
        const [observation,from_x,from_y]=await endpoint({json.dumps(src)},'Source');
        const [destination,to_x,to_y]=await endpoint({json.dumps(dst)},'Accept');
        const args={{observation,from_x,from_y,destination,to_x,to_y}};
        try {{await sky.drag_between({{...args, background_only:true}});throw Error('strict input');}}
        catch(error) {{ if(error.code!=='SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE') throw error; }}
        nodeRepl.write(JSON.stringify(await sky.drag_between(args)));
    }}""",
    )


def exercise(
    folder: Path, binary: Path, client: McpClient, mode: str, cell: Cell | None = None
) -> None:
    token = uuid.uuid4().hex
    with (
        fixture(binary, folder, DEST, "", mode) as dst,
        fixture(binary, folder, SOURCE, token, mode) as src,
    ):
        assert src["pid"] != dst["pid"]

        def events(role: str) -> list[str]:
            return [
                r["event"]
                for r in lines(folder / f"{role}.log")
                if r["event"] not in ("state", "pressed", "released")
            ]

        def state(role: str) -> list[list[str]]:
            command(folder, role, "read")
            return json.loads((folder / (role + ".json")).read_text())

        receipt: Payload = {"direction": mode, "cases": {}}
        for role in (SOURCE, DEST):
            ready = lines(folder / (role + ".log"))[0]
            receipt[role] = {k: ready[k] for k in ("frame", "scale", "window")}
        cases = ["foreground", "stale", "cancel"]
        if cell:
            bring_forward(DEST, dst["pid"], "front")
            bring_forward(SOURCE, src["pid"], "front")
            first, x, y = observe(client, src, "Source")
            call(
                client,
                "desktop_pointer",
                operation="click",
                x=x,
                y=y,
                **appshot_action_fences(first),
            )
            wait_for(lambda: events(SOURCE)[-2:] == ["down", "up"], "observed click preflight")
            observe(client, src, "Source")
            cases = [
                "foreground",
                "js",
                "reject",
                "strict",
                "reversed",
                "intervening",
                "intervening-source",
                "source-stale",
                "foreign",
                "blocked",
                "stale",
                "shift",
                "backstop",
                "cancel",
                "kill",
                "reader",
                "close",
            ]
        for case in cases:
            command(folder, DEST, "reset")
            command(folder, SOURCE, "reset")
            front = DEST if case in ("js", "strict", "blocked") else SOURCE
            if cell:
                bring_forward(front, (dst if front == DEST else src)["pid"], "front")
            else:
                call(client, "activate_window", **dst)
                call(client, "activate_window", **src)
            time.sleep(0.15)
            assert state(DEST) == [[], []]
            before = lines(folder / (DEST + ".log"))[-1]
            assert (
                before["buttons"] == 0 and before["front"] == (dst if front == DEST else src)["pid"]
            ), before
            offset = len(lines(folder / (DEST + ".log")))
            i, j = len(events(SOURCE)), len(events(DEST))
            args = pair(client, src, dst, "Reject" if case == "reject" else "Accept")
            if case == "stale":
                command(folder, DEST, "shift")
            if case == "blocked":
                command(folder, DEST, "block")
            if case == "intervening":
                observe(client, dst, "Accept")
            if case == "intervening-source":
                observe(client, src, "Source")
            if case == "source-stale":
                command(folder, SOURCE, "shift")
            if case == "reversed":
                args["destination"], source = (
                    {k: args[k] for k in ("window_id", "pid", "appshot_id", "snapshot_id")},
                    args["destination"],
                )
                args.update(source)
            if cell:
                for role, target in ((SOURCE, src), (DEST, dst)):
                    initial = lines(folder / (role + ".log"))[0]
                    check = sample(initial["center_x"], initial["center_y"])
                    (EVIDENCE / f"{case}-{role}-before.json").write_text(json.dumps(check))
                    if case not in ("stale", "blocked", "source-stale"):
                        assert check.get("hit") == target["pid"], (case, role, check.get("hit"))
            refused = case in (
                "strict",
                "reversed",
                "intervening",
                "intervening-source",
                "source-stale",
                "blocked",
                "stale",
                "foreign",
            )
            accepted = case in ("foreground", "js")
            if case == "js":
                assert cell
                result = javascript(cell, src, dst)
            elif refused:
                if case == "foreign":
                    with closing(installed_client(environment())) as other:
                        other.initialize()
                        result = call(other, "desktop_pointer", "SnapshotStale", **args)
                elif case == "strict":
                    result = call(
                        client,
                        "desktop_pointer",
                        "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
                        background_only=True,
                        **args,
                    )
                else:
                    result = call(client, "desktop_pointer", "SnapshotStale", **args)
            elif case in ("foreground", "reject"):
                result = call(client, "desktop_pointer", **args)
                call(client, "desktop_pointer", "SnapshotStale", **args)
            else:
                with (
                    closing(installed_client(environment()))
                    if case in ("kill", "reader")
                    else nullcontext(client) as victim
                ):
                    if victim is not client:
                        victim.initialize()
                        args = pair(victim, src, dst)
                    submit(victim, args, "desktop_pointer", **args)
                    wait_for(
                        lambda case=case, i=i, j=j: (
                            "Accept" in events(DEST)[j:]
                            if case in ("cancel", "backstop")
                            else "session" in events(SOURCE)[i:]
                        ),
                        "native session",
                        3,
                    )
                    if case in ("shift", "close", "backstop"):
                        command(folder, DEST, case)
                    else:
                        interrupt(victim, case)
                    result = response(victim) if victim is client else {"code": "disconnected"}
                    assert result["code"] == (
                        "SKY_CUA_ACTION_OUTCOME_UNKNOWN" if victim is client else "disconnected"
                    ), result
            if not refused:
                wait_for(
                    lambda accepted=accepted, i=i: (
                        ("finished" if accepted else "cancelled") in events(SOURCE)[i:]
                    ),
                    case,
                    3,
                )
            time.sleep(0.25)
            callbacks = events(SOURCE)[i:], events(DEST)[j:]
            received = state(DEST)
            after = lines(folder / (DEST + ".log"))[-1]
            changes = [
                r["event"]
                for r in lines(folder / (DEST + ".log"))[offset:]
                if r["event"] in ("pressed", "released")
            ]
            entry = {
                "code": result["code"],
                "source": dict(Counter(callbacks[0])),
                "receiver": dict(Counter(callbacks[1])),
                "token_match": received[0] == [token],
                "reads": len(received[0]),
                "decoy_reads": len(received[1]),
                "buttons": after["buttons"],
                "releases": changes.count("released"),
                "pointer": after["pointer"],
            }
            receipt["cases"][case] = entry
            if cell:
                print(case, json.dumps(entry), flush=True)
            assert after["buttons"] == 0 and changes == (
                [] if refused else ["pressed", "released"]
            ), entry
            assert received == ([[token], []] if accepted else [[], []]), entry
            assert not any("Decoy" in e or "unexpected" in e for e in callbacks[1]), entry
            if cell:
                (EVIDENCE / f"{case}-after.json").write_text(
                    json.dumps({"result": result, "state": sample()})
                )
            if refused:
                assert (
                    callbacks == ([], [])
                    and before["pointer"] == after["pointer"]
                    and before["front"] == after["front"]
                )
            elif accepted:
                assert result["success"] and "unverified" in result["message"]
                assert callbacks == (["down", "session", "finished"], ["Accept", "perform-Accept"])
                assert after["front"] == src["pid"]
                assert abs(after["pointer"][0] - after["center_x"]) < 1
                assert abs(after["pointer"][1] - after["center_y"]) < 1
                observe(client, dst, "Accept")
            else:
                # Escape can end AppKit tracking before the one cleanup release.
                cancelled = ["down", "session", "cancelled"]
                assert callbacks[0] in (cancelled, [*cancelled, "up"]), entry
                if case == "reject":
                    assert "Reject" in callbacks[1]
                assert not any(e.startswith("perform") for e in callbacks[1])

        print(json.dumps(receipt, separators=(",", ":")), flush=True)


def run_cross_drag() -> None:
    install()
    restart_service()
    env = environment()
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed service")
        assert start_service("cua") == peer
        with (
            closing(installed_client(env)) as client,
            installed_repl(
                LAUNCHER.parent / "node_repl", INSTALL / "bin/node", RUNTIME, env
            ) as cell,
        ):
            client.initialize()
            try:
                exercise(CONTROL, BUILD / "CrossDrag", client, "guest", cell)
            finally:
                for path in CONTROL.glob("Drag*.log"):
                    shutil.copy2(path, EVIDENCE)
            assert service_pid() == peer


def hardware() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hardware", action="store_true", required=True)
    parser.add_argument("--client", type=Path, required=True)
    args = parser.parse_args()
    if not __debug__ or os.environ.get("SKY_BOX") or not args.client.is_absolute():
        parser.error("Use an explicit absolute installed client path with assertions enabled")
    with tempfile.TemporaryDirectory(prefix="sky-drag-") as tmp:
        binary = Path(tmp) / "CrossDrag"
        subprocess.run(
            ["xcrun", "swiftc", Path(__file__).with_name("CrossDrag.swift"), "-o", binary],
            check=True,
        )
        with closing(
            McpClient(
                [str(args.client), "mcp"],
                cwd=Path(tmp),
                extra_env={"SKY_CUA_SURFACES": "desktop"},
                gate_deploy=False,
            )
        ) as client:
            client.initialize()
            for mode in ("to-left", "to-right"):
                exercise(Path(tmp) / mode, binary, client, mode)


if __name__ == "__main__":
    hardware()
