"""Cancel installed MCP calls at observable AppKit boundaries in Sky Box."""

from __future__ import annotations

import json
import time
from collections.abc import Iterator
from contextlib import closing, contextmanager

from _mcp_stdio import McpClient
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import (
    RUNTIME,
    SERVICE,
    environment,
    install,
    installed_client,
    restart_service,
    service_pid,
)
from macos_qa.cua import WIDTH, start_service
from macos_qa.delivery import Desktop, Payload, control, save
from macos_qa.probes import (
    CONTROL,
    EVIDENCE,
    bring_forward,
    fixture,
    process,
    sample,
    send_command,
    wait_for,
)


@contextmanager
def subject(desktop: Desktop, mode: str) -> Iterator[McpClient]:
    # Reuse the connection and request ID after explicit cancellation.
    if mode == "cancel":
        yield desktop.client
    else:
        with closing(installed_client(desktop.env)) as client:
            client.initialize()
            yield client


def admissions() -> int:
    return (EVIDENCE / "daemon.log").read_text().count("MCP input waiting for desktop lane")


def submit(client: McpClient, shot: Payload, tool: str, **args: object) -> None:
    params = {"name": tool, "arguments": {**appshot_action_fences(shot), **args}}
    client._write_message({"jsonrpc": "2.0", "id": 77, "method": "tools/call", "params": params})


def response(client: McpClient) -> Payload:
    reply = client._read_message()
    assert reply["id"] == 77, reply
    return grouped_structured_result(reply["result"])


def read_field() -> str:
    result = CONTROL / "readback"
    result.unlink(missing_ok=True)
    send_command(CONTROL / "Repl", "read")
    wait_for(result.is_file, "independent AppKit field read")
    sibling, target = json.loads(result.read_text())
    assert sibling == ["Sibling", "0", "Sibling original"], sibling
    assert target[:2] == ["Repl", "0"], target
    return str(target[2])


def interrupt(client: McpClient, mode: str) -> None:
    if mode == "cancel":
        client.notify("notifications/cancelled", {"requestId": 77})
        return
    if mode == "kill":
        client.proc.kill()
    else:
        # Leave stdin open so loss of the response reader is the only signal.
        assert client.proc.stdout
        client.proc.stdout.close()
        return
    client.proc.wait(timeout=5)


def releases() -> list[Payload]:
    return [
        json.loads(line)
        for line in (EVIDENCE / "Repl.log").read_text().splitlines()
        if '"release_x"' in line
    ]


def drag_case(desktop: Desktop, owner: int, mode: str) -> None:
    marker = CONTROL / "drag-started"
    shot = desktop.observe(owner)
    prior = len(releases())
    marker.unlink(missing_ok=True)
    drag = {"operation": "drag", "from_x": 24, "from_y": 56, "to_x": 278, "to_y": 56}
    with subject(desktop, mode) as victim:
        submit(victim, shot, "desktop_pointer", **drag)
        wait_for(marker.is_file, "AppKit mouse down")
        interrupt(victim, mode)
        outcome = response(victim) if mode == "cancel" else {}
        wait_for(lambda: len(releases()) > prior, "release after interruption")
    time.sleep(0.5)
    partial = releases()[prior:]
    print(mode, "drag", outcome.get("code"), partial, flush=True)
    save(mode + "-drag", {"outcome": outcome, "releases": partial})
    assert len(partial) == 1 and partial[0]["window"] == owner
    assert partial[0]["release_x"] < 278 * 510 / WIDTH - 10
    assert mode != "cancel" or outcome["code"] == "CuaActionOutcomeUnknown"

    state = sample()
    assert state["buttons"] == state["modifiers"] == 0


def focus_editor(desktop: Desktop, owner: int) -> None:
    shot = desktop.observe(owner)
    field = control(shot, "text", "Edit Repl")["bounds"]
    desktop.call(
        "desktop_pointer",
        operation="click",
        **appshot_action_fences(shot),
        x=field["x"] + 0.8 * field["width"],
        y=field["y"] + 0.5 * field["height"],
    )


def typing_case(desktop: Desktop, owner: int, cover: int, mode: str) -> None:
    client = desktop.client
    covered_since = time.time()
    before = read_field()
    shot = desktop.observe(owner)
    text = "a" * 1600 + "suffix"
    with subject(desktop, mode) as victim, closing(installed_client(desktop.env)) as queued:
        queued.initialize()
        submit(victim, shot, "desktop_keyboard", operation="type_text", text=text)
        wait_for(lambda: read_field() != before, "first typed segment")
        previous = admissions()
        submit(queued, shot, "desktop_keyboard", operation="press_key", key="k")
        wait_for(lambda: admissions() > previous, "queued key reached the service")
        interrupt(queued, mode)
        # Another complete segment on the other connection proves that
        # cancelling the queued key did not cancel its same-ID neighbour.
        active = read_field()
        wait_for(lambda: read_field() != active, "typing continued on the other connection")
        interrupt(victim, mode)
        outcome = response(victim) if mode == "cancel" else {}
        queued_result = response(queued) if mode == "cancel" else {}
        time.sleep(0.5)
        after = read_field()
        time.sleep(1.5)
        assert after == read_field()
    save(mode + "-typing", {"queued": queued_result, "outcome": outcome, "field": after})
    print(
        mode,
        "typing",
        len(after),
        after[-10:],
        outcome.get("code"),
        "queue",
        queued_result.get("code"),
        flush=True,
    )
    assert mode != "cancel" or queued_result["code"] == "Cancelled"
    assert after.startswith(before) and len(before) < len(after) < len(before + text)
    assert "suffix" not in after
    assert mode != "cancel" or outcome["code"] == "CuaActionOutcomeUnknown"
    assert '"key":' not in (EVIDENCE / "Repl.log").read_text()
    state = sample()
    assert state["buttons"] == state["modifiers"] == 0 and state["front"] == cover
    log = (EVIDENCE / "Cover.log").read_text()
    assert not any(key in log for key in ('"down"', '"key"', '"changed"'))
    assert not any(
        json.loads(line)["time"] >= covered_since
        for line in log.splitlines()
        if '"resigned"' in line
    )
    client.notify("notifications/cancelled", {"requestId": 77})
    submit(client, desktop.observe(owner), "desktop_keyboard", operation="type_text", text="fresh")
    if mode == "cancel":
        assert client.proc.stdin
        client.proc.stdin.close()
    assert response(client)["success"]
    time.sleep(0.5)
    assert read_field() == after + "fresh"


def run_cancellation() -> None:
    install()
    restart_service()
    env = environment()
    env["SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH"] = str(WIDTH)
    env["RUST_LOG"] = "info,sky_cua_service::daemon::desktop=debug"
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed service socket")
        assert start_service("cua") == peer
        modes = ("kill", "lost-output", "cancel")
        with (
            fixture("Repl") as pid,
            fixture("Cover", "full", str(pid)) as cover,
            closing(installed_client(env)) as client,
        ):
            desktop = Desktop(client, env)
            owner = desktop.window(pid, "Repl 0")
            assert service_pid() == peer
            bring_forward("Repl", pid)
            for mode in modes:
                drag_case(desktop, owner, mode)
            focus_editor(desktop, owner)
            bring_forward("Cover", cover, "full")
            for mode in modes:
                typing_case(desktop, owner, cover, mode)
            assert len(releases()) == len(modes)
            assert service_pid() == peer
