"""Prove the installed Darwin JavaScript facade against independently sampled AppKit windows."""

from __future__ import annotations

import hashlib
import json
import socket
import time
from contextlib import closing, nullcontext
from typing import Any

from live_desktop_smoke import appshot_action_fences
from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    RUNTIME,
    SERVICE,
    Session,
    environment,
    executable,
    install,
    installed_client,
    restart_service,
    service_pid,
)
from macos_qa.delivery import (
    Desktop,
    ToolFailure,
    control,
    coordinates,
    save,
    verify_trace,
    window_state,
)
from macos_qa.packaging import Cell, cleanup_service, installed_repl, lifecycle, quit_service
from macos_qa.probes import (
    CONTROL,
    EVIDENCE,
    bring_forward,
    fixture,
    sample,
    send_command,
    wait_for,
)

Payload = dict[str, Any]
WIDTH = 306
CAPTURE = "sky.get_app_state({ request_id: 'check', target })"


def start_service(suite: str, target: int | None = None) -> int:
    with closing(Session("cua", model_width=WIDTH)) as live:
        pid = service_pid()
        assert executable(pid) == str(SERVICE)
        grants = live.grants()
        record = {
            "pid": pid,
            "grants": sorted(grants),
            "sha256": hashlib.sha256(SERVICE.read_bytes()).hexdigest(),
        }
        save(f"repl-service-{pid}", record)
        lifecycle("doctor", **record)
        if target is not None:
            checkpoint("doctor", target, pid, grants=sorted(grants), sha256=record["sha256"])
        manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
        assert record["sha256"] == manifest["sha256"][str(SERVICE.relative_to(INSTALL))]
        assert service_pid() == pid
        print("Installed service", record, flush=True)
        assert (
            grants
            == {
                "cua": {"screen_capture", "accessibility", "post_event"},
                "cua-screen-only": {"screen_capture"},
                "cua-denied": set(),
            }[suite]
        )
        return pid


def fixture_rows() -> list[list[str]]:
    result = CONTROL / "readback"
    result.unlink(missing_ok=True)
    send_command(CONTROL / "Repl", "read")
    wait_for(result.is_file, "fixture readback")
    return json.loads(result.read_text())


def expected_rows(count: int, value: str = "Repl original") -> list[list[str]]:
    return [["Sibling", "0", "Sibling original"], ["Repl", str(count), value]]


def readback(count: int, value: str = "Repl original") -> None:
    rows = fixture_rows()
    assert rows == expected_rows(count, value), rows


def capture(cell: Cell, label: str, *, frontmost: bool = False) -> Payload:
    request = "sky.appshot_capture({request_id:'front',frontmost:true})" if frontmost else CAPTURE
    shot = cell(label, f"shot = await {request}; show(shot);")
    save(f"repl-{label}", shot)
    assert shot["image"]["dimensions"]["width"] == WIDTH
    assert shot["appshot"]["bounds"]["width"] == 510
    assert shot["ax_status"] == "available"
    return shot


def button(shot: Payload) -> tuple[tuple[float, float], Payload]:
    envelope = shot["appshot"]
    element = control(envelope["semantic_projection"], "button", "Count Repl")
    assert element["bounds"]["space"] == "stream_pixels"
    return coordinates(
        envelope["bounds"], element["bounds"], WIDTH, shot["image"]["dimensions"]["height"]
    )


def action(cell: Cell, method: str, label: str | None = None, /, **fields: Any) -> Payload:
    operation = f"sky.{method}({{ observation: shot.observation, ...{json.dumps(fields)} }})"
    outcome = cell(method, f"show(await {operation})")
    save("repl-" + (label or method), outcome)
    assert outcome["success"], outcome
    return outcome


def covered(cell: Cell, pid: int, cover: int, owner: int, sibling: int) -> None:
    before: Payload = {}
    order: list[int] = []

    def cover_above_target() -> bool:
        nonlocal before, order
        before = sample()
        order = [w["id"] for w in before["windows"] if w["pid"] in (cover, pid) and w["layer"] == 0]
        return len(order) == 3 and order[1:] == [owner, sibling] and before["front"] == cover

    # The cover can become the front app before macOS orders its window above the target.
    wait_for(cover_above_target, "cover window ordered above target", 3)
    start = time.time()
    point, _ = button(capture(cell, "keyboard"))
    assert sample(*point)["hit"] == cover
    key = action(cell, "press_key", key="k")
    key_returned = time.time()
    assert "ProcessTargetedInput" in {d["code"] for d in key["diagnostics"]}, key
    readback(1)
    time.sleep(0.5)

    point, pixels = button(capture(cell, "covered"))
    assert sample(*point)["hit"] == cover
    clicking = time.time()
    outcome = action(cell, "click", **pixels)
    returned = time.time()
    codes = {d["code"] for d in outcome["diagnostics"]}
    assert "ProcessTargetedInput" in codes, outcome
    readback(2)
    time.sleep(0.5)
    after = sample(*point)
    assert after["front"] == cover and after["pointer"] == before["pointer"]
    assert window_state(after, sibling) == window_state(before, sibling)
    log = (EVIDENCE / "Cover.log").read_text()
    assert all(field not in log for field in ('"down"', '"key"', '"changed"', '"resigned"'))
    trace = [json.loads(row) for row in log.splitlines() if '"order"' in row]
    trace = [row for row in trace if row["time"] >= start]
    # AppKit can order the clicked window above the still-active cover. Only
    # accept that exact transition during the click with an explicit diagnostic.
    split = next((i for i, row in enumerate(trace) if row["order"] != order), len(trace))
    raised = split < len(trace)
    assert raised == ("WindowOrderChanged" in codes), (outcome, trace[split : split + 1])
    assert after["hit"] == (pid if raised else cover)
    verify_trace(
        trace[:split], order, before["pointer"], returned=key_returned, settling=key_returned + 0.35
    )
    if raised:
        assert clicking <= trace[split]["time"] <= returned
    final_order = [owner, order[0], sibling] if raised else order
    verify_trace(
        trace[split:] if raised else trace,
        final_order,
        before["pointer"],
        returned=returned,
        settling=returned + 0.35,
    )
    save(
        "repl-covered-trace",
        {"before": before, "after": after, "samples": len(trace), "point": point, "pixels": pixels},
    )
    print(
        f"Targeted key and click. {len(trace)} samples, stack {order} to {final_order}, pointer {before['pointer']}",
        flush=True,
    )

    if raised:
        bring_forward("Cover", cover, "full")
    point, pixels = button(capture(cell, "secondary"))
    assert sample(*point)["hit"] == cover
    result = action(cell, "perform_secondary_action", **pixels)
    assert "ProcessTargetedInputUnavailable" in {d["code"] for d in result["diagnostics"]}, result
    after = sample(*point)
    save("repl-foreground", after)
    assert after["front"] == after["hit"] == pid and after["pointer"] != before["pointer"]
    assert all(abs(a - b) < 2 for a, b in zip(point, after["pointer"], strict=True))
    assert after["buttons"] == after["modifiers"] == 0
    readback(3)


def stale(cell: Cell, label: str) -> None:
    result = cell(
        label,
        "show(await sky.press_key({observation:shot.observation,key:'k'}).then(()=> 'sent',e=>e.code))",
    )
    assert result == "SnapshotStale", result
    readback(3, "verified")


def edit_and_recover(cell: Cell, pid: int, owner: int, peer: int) -> None:
    shot = capture(cell, "edit")
    elements = shot["appshot"]["semantic_projection"]["elements"]
    save("repl-elements", elements)
    fields = [e for e in elements if e.get("value") == "Repl original"]
    assert len(fields) == 1, fields
    before = sample()
    outcome = action(cell, "set_value", element_index=fields[0]["element_index"], value="verified")
    assert "AXValue" in outcome["message"], outcome
    assert sample()["pointer"] == before["pointer"]
    readback(3, "verified")
    fresh = capture(cell, "before-shift")
    assert any(
        e.get("value") == "verified" for e in fresh["appshot"]["semantic_projection"]["elements"]
    )
    previous = window_state(sample(), owner)["bounds"]
    send_command(CONTROL / "Repl", "shift")
    wait_for(
        lambda: window_state(sample(), owner)["bounds"]["X"] == previous["X"] + 35, "window shift"
    )
    stale(cell, "moved-window")
    capture(cell, "before-restart")
    checkpoint("before-restart", pid, peer)
    quit_service(RUNTIME / "service.sock", SERVICE, peer)
    successor = start_service("cua", pid)
    assert successor != peer
    assert cell("Reconnect", f"show((await sky.list_apps()).some(a=>a.pid==={pid}))")
    stale(cell, "service-restarted")
    checkpoint("stale-refused", pid, successor)
    capture(cell, "after-restart")
    action(cell, "press_key", "recovered-key", key="k")
    time.sleep(0.5)
    outcome = checkpoint("fresh-key", pid, successor)
    assert outcome["verified"] and outcome["counts"] == [0, 4], outcome
    assert outcome["buttons"] == outcome["modifiers"] == 0
    readback(4, "verified")
    print("Verified AX edit, stale refusals and single effect after restart", flush=True)


def foreground(cell: Cell, pid: int, owner: int, cover: int) -> None:
    bring_forward("Cover", cover, "full")
    capture(cell, "inactive")
    before = sample()
    assert before["front"] == cover
    action(cell, "activate_window")
    after = sample()
    assert after["front"] == pid and after["pointer"] == before["pointer"]
    assert next(w["id"] for w in after["windows"] if w["pid"] == pid and w["layer"] == 0) == owner

    shot = capture(cell, "active", frontmost=True)
    assert shot["observation"]["window_id"] == str(owner) and shot["observation"]["pid"] == pid
    _, pixels = button(shot)
    action(cell, "scroll", direction="down", **pixels)
    log = EVIDENCE / "Repl.log"
    wait_for(lambda: '"wheel"' in log.read_text(), "foreground wheel")
    wheels = [json.loads(row) for row in log.read_text().splitlines() if '"wheel"' in row]
    assert {row["window"] for row in wheels} == {owner}, wheels

    shot = capture(cell, "editor")
    envelope = shot["appshot"]
    fields = [
        e for e in envelope["semantic_projection"]["elements"] if e.get("value") == "verified"
    ]
    assert len(fields) == 1, fields
    _, pixels = coordinates(
        envelope["bounds"],
        fields[0]["bounds"],
        WIDTH,
        shot["image"]["dimensions"]["height"],
        offset=(0.8, 0.5),
    )
    action(cell, "click", "focus-editor", **pixels)
    capture(cell, "typing")
    action(cell, "type_text", text=" reply")
    time.sleep(0.5)
    readback(4, "verified reply")
    state = sample()
    assert state["front"] == pid and state["buttons"] == state["modifiers"] == 0
    print("Verified explicit activation, wheel recipient and typed suffix", flush=True)


def drags(cell: Cell, owner: int) -> None:
    # Both points sit on the fixture's blank content strip above the button.
    drag = {"from_x": 24, "from_y": 56, "to_x": 278, "to_y": 56}
    marker = CONTROL / "drag-started"

    def releases() -> list[Payload]:
        return [
            json.loads(line)
            for line in (EVIDENCE / "Repl.log").read_text().splitlines()
            if '"release_x"' in line
        ]

    capture(cell, "drag-start")
    prior = len(releases())
    action(cell, "drag", **drag)
    wait_for(lambda: len(releases()) > prior, "release after drag")
    full = releases()[prior:]
    assert len(full) == 1 and full[0]["window"] == owner, full
    assert abs(full[0]["release_x"] - drag["to_x"] * 510 / WIDTH) < 2, full

    capture(cell, "cancel-drag")
    marker.unlink(missing_ok=True)
    # Cancel upon the AppKit callback, never on a guessed fixed delay.
    result = cell(
        "Cancel after down",
        f"""
        const fs = await import('node:fs');
        const interrupt = new AbortController();
        const timer = setInterval(() => {{
            if (fs.existsSync({json.dumps(str(marker))})) interrupt.abort();
        }}, 4);
        try {{
            show(await sky.drag({{observation:shot.observation,...{json.dumps(drag)}}},
                {{signal:interrupt.signal}}).then(()=>'completed',e=>e.code));
        }} finally {{ clearInterval(timer); }}
        """,
    )
    assert result == "SKY_CUA_ACTION_OUTCOME_UNKNOWN", result
    wait_for(lambda: len(releases()) > prior + 1, "release after abort")
    time.sleep(0.5)
    partial = releases()[prior + 1 :]
    assert len(partial) == 1 and partial[0]["window"] == owner, partial
    assert partial[0]["release_x"] < full[0]["release_x"] - 10, partial
    state = sample()
    assert state["buttons"] == state["modifiers"] == 0
    readback(3)
    print("Completed and interrupted drag release points", full, partial, flush=True)

    # Kill the actual kernel through the host after the physical down event.
    current = capture(cell, "cancel-cell")
    marker.unlink(missing_ok=True)
    cell(
        "Cancel cell after down",
        f"await sky.drag({{observation:shot.observation,...{json.dumps(drag)}}})",
        cancel_when=lambda _: wait_for(marker.is_file, "drag down in installed REPL"),
    )
    wait_for(lambda: len(releases()) > prior + 2, "release after kernel exit")
    time.sleep(0.5)
    interrupted = releases()[prior + 2 :]
    assert len(interrupted) == 1 and interrupted[0]["window"] == owner, interrupted
    assert interrupted[0]["release_x"] < full[0]["release_x"] - 10, interrupted
    state = sample()
    assert state["buttons"] == state["modifiers"] == 0
    readback(3)
    print("MCP cancellation released drag", interrupted, flush=True)
    # The next cell uses a new kernel. Recreate bindings, never the action.
    identity = {"window_id": str(owner), "pid": current["observation"]["pid"]}
    assert (
        cell(
            "Reconnect after kernel cancellation",
            "const {sky}=await import('@heliasar/sky-cua');"
            "const show=value=>nodeRepl.write(JSON.stringify(value)); let shot;"
            f"const target={json.dumps(identity)};show(target);",
        )
        == identity
    )


def queued_cancellation(cell: Cell, owner: int) -> None:
    """Cancel a key while a checked press holds the desktop writer.

    The fixture counts the press but withholds its title until told, so the
    press stays inside the writer. The 96-read limit can end the wait before
    the five-second deadline. If it does, the press reports an unknown outcome
    and this check fails.
    """
    shot = capture(cell, "queued")
    observation = shot["observation"]
    assert observation["window_id"] == str(owner)
    projection = shot["appshot"]["semantic_projection"]
    press = {
        "kind": "press",
        "element_index": control(projection, "button", "Count Repl")["element_index"],
    }
    log = EVIDENCE / "Repl.log"
    prior = len(log.read_text().splitlines())
    hold, queued = CONTROL / "hold-title", CONTROL / "queue-check"
    record: Payload = {}

    def rows() -> list[Payload]:
        return [json.loads(row) for row in log.read_text().splitlines()[prior:]]

    def send(channel: socket.socket, turn: str, operation: Payload, **fields: Any) -> None:
        context = {
            "session_id": "guest-repl",
            "turn_id": turn,
            "appshot_id": observation["appshot_id"],
            "deadline_ms": fields.pop("deadline_ms", 5000),
        }
        frame = {
            "type": "mac_action",
            "context": context,
            "window": {"window_id": str(owner), "pid": observation["pid"]},
            "snapshot_id": observation["snapshot_id"],
            "operation": operation,
            "post_action_sleep_ms": 0,
            **fields,
        }
        channel.connect(str(RUNTIME / "service.sock"))
        channel.sendall((json.dumps(frame) + "\n").encode())

    def probe(label: str, turn: str) -> str:
        """Ask for the writer with an observation that can never act."""
        with socket.socket(socket.AF_UNIX) as channel:
            channel.settimeout(2)
            key = {"kind": "press_key", "key": "k"}
            send(channel, turn, key, snapshot_id="invalid-probe", deadline_ms=50)
            with channel.makefile("rb") as stream:
                response = json.loads(stream.readline())
        record[label] = response
        assert response["type"] == "error", response
        if response["code"] == "SKY_CUA_DEADLINE_EXCEEDED":
            assert "waiting for the desktop lane" in response["message"], response
            return "writer held"
        return response["code"]

    def registered(turn: str) -> None:
        wait_for(queued.is_file, "REPL submitted input")
        record["turn"] = turn
        assert probe("queued", turn) == "SKY_CUA_DUPLICATE_ACTIVE_TURN", record

    queued.unlink(missing_ok=True)
    hold.touch()
    try:
        with socket.socket(socket.AF_UNIX) as blocker:
            blocker.settimeout(8)
            effect = {"kind": "window_title", "expected": "Repl 5"}
            send(blocker, "hold-desktop", press, effect=effect)
            wait_for(lambda: bool(rows()), "checked press")
            assert probe("held", "before-queue") == "writer held", record
            cell(
                "Cancel queued key",
                "const queued=sky.press_key({observation:shot.observation,key:'k'});"
                "await new Promise(r=>setTimeout(r,75));"
                f"(await import('node:fs')).writeFileSync({json.dumps(str(queued))},'');"
                "await queued;",
                cancel_when=registered,
            )
            # The cancelled turn must end while the press still owns the writer.
            wait_for(
                lambda: probe("withdrawn", record["turn"]) == "writer held",
                "cancelled turn to end behind the writer",
                seconds=1,
            )
            assert probe("holder", "hold-desktop") == "SKY_CUA_DUPLICATE_ACTIVE_TURN", record
            assert len(rows()) == 1, rows()
            send_command(CONTROL / "Repl", "publish")
            with blocker.makefile("rb") as stream:
                record["press"] = result = json.loads(stream.readline())
        assert result["type"] == "mac_action" and result["outcome"]["success"], result
        assert result["effect"]["outcome"] == "verified", result
        # The lane is fair. Reaching validation means nothing is still queued.
        assert probe("drained", "after-queue") == "SnapshotStale", record
        time.sleep(0.5)
        assert rows() == [{"changed": "Repl", "value": 5, "window": owner}], rows()
        readback(5, "verified reply")
    finally:
        hold.unlink(missing_ok=True)
        save("repl-queue", record | {"input": rows()})
    print("MCP cancellation withdrew a queued key while a press held the writer", flush=True)


def redirects() -> list[Payload]:
    log = (EVIDENCE / "Repl.log").read_text()
    return [json.loads(row) for row in log.splitlines() if '"redirect"' in row]


def focus_multiline(count: int, value: str) -> list[list[str]]:
    """Use a native text view for an edit that requires a confirmed single selection."""
    command = CONTROL / "Repl"
    send_command(command, "multiline")
    wait_for(lambda: not command.exists(), "multiline focus")
    sibling, main = expected_rows(count, value)
    expected = [sibling, [*main, "start end", "{5, 0}"]]
    assert fixture_rows() == expected
    return expected


def redirected_typing(cell: Cell, pid: int, owner: int, sibling: int) -> None:
    # Return changes the key window synchronously. A stray suffix 'k' would
    # increment the new recipient's independent counter.
    expected = focus_multiline(5, "verified reply")
    prior = len(redirects())
    (CONTROL / "redirect").touch()
    target = {"pid": pid, "window_id": str(owner)}
    result = cell(
        "Stop typing after focus change",
        "const {sky}=await import('@heliasar/sky-cua');"
        f"const shot=await sky.get_app_state({{request_id:'redirect',target:{json.dumps(target)}}});"
        r"const code=await sky.type_text({observation:shot.observation,text:'\nk'}).then(()=>'completed',e=>e.code);"
        "nodeRepl.write(JSON.stringify(code));",
    )
    time.sleep(0.5)
    seen = redirects()[prior:]
    assert len(seen) == 1 and seen[0]["keyWindow"] == sibling, seen
    assert result == "SKY_CUA_ACTION_OUTCOME_UNKNOWN", result
    assert fixture_rows() == expected
    state = sample()
    assert state["buttons"] == state["modifiers"] == 0
    print("Return changed key window and no suffix was posted", flush=True)


def settled_typing(
    desktop: Desktop, label: str, window: int, text: str, *, replace: str | None = None
) -> Payload:
    """Type once and save what settled, so the caller judges only kept evidence.

    With `replace`, set that editor's value after the fixture withdraws its
    setter, which leaves only the physical click, Select All and typing.
    """
    log = EVIDENCE / "Repl.log"
    before, prior = fixture_rows(), len(log.read_text().splitlines())
    shot = desktop.observe(window)
    tool, fields = "desktop_keyboard", {"operation": "type_text", "text": text}
    if replace:
        field = control(shot, "text", replace)
        assert "set_value" in field["semantic_actions"], field
        command = CONTROL / "Repl"
        send_command(command, "withdraw")
        wait_for(lambda: not command.exists(), "setter withdrawal")
        tool, fields = "desktop_set_value", {"element_index": field["element_index"], "value": text}
    error = None
    try:
        result = desktop.call(tool, **fields, **appshot_action_fences(shot))
    except ToolFailure as failure:
        result = failure.result
        error = result.get("code", "missing code")
    # The fixture's "uptime" uses this same clock.
    returned = time.monotonic()
    # Outlasts a deferred redirect, a late suffix and a replay.
    time.sleep(2)
    record = {
        "label": label,
        "error": error,
        "result": result,
        "returned": returned,
        "before": before,
        "after": fixture_rows(),
        "events": [
            json.loads(row) for row in log.read_text().splitlines()[prior:] if row.startswith("{")
        ],
        "front": sample()["front"],
    }
    save(label, record)
    return record


def plain_typing(
    desktop: Desktop, label: str, shot: Payload, cover: int, text: str, mode: str | None = ""
) -> Payload:
    """Type once and save both readbacks and every receiver's log before any judgment.

    A `mode` makes the fixtures log each key, and "swallow" also makes the
    focused one-line editor drop it. None leaves their usual key handling.
    """
    logs = [EVIDENCE / f"{name}.log" for name in ("Repl", "Cover")]
    prior = [len(log.read_text().splitlines()) for log in logs]
    marker = CONTROL / "plain-typing"
    if mode is not None:
        marker.write_text(mode)
    error = None
    try:
        started = time.monotonic()
        try:
            result = desktop.call(
                "desktop_keyboard", operation="type_text", text=text, **appshot_action_fences(shot)
            )
        except ToolFailure as failure:
            result = failure.result
            error = result.get("code", "missing code")
        except RuntimeError as failure:
            # A lost reply says nothing about which keys were delivered.
            result, error = {}, str(failure)
        returned = time.monotonic()
        time.sleep(0.5)
        first = fixture_rows()
        observed = time.monotonic()
        time.sleep(max(0, returned + 2 - observed))
        final = fixture_rows()
        settled = time.monotonic()
    finally:
        marker.unlink(missing_ok=True)
    rows = [
        json.loads(row)
        for log, start in zip(logs, prior, strict=True)
        for row in log.read_text().splitlines()[start:]
        if row.startswith("{")
    ]
    state = sample()
    record = {
        "label": label,
        "error": error,
        "result": result,
        "started": started,
        "returned": returned,
        "observed": observed,
        "settled": settled,
        "first": first,
        "final": final,
        "owner": int(shot["window_id"]),
        "events": [e for e in rows if "plain" in e],
        "other": [e for e in rows if "plain" not in e],
        "front": state["front"],
        "cover": [w for w in state["windows"] if w["pid"] == cover and w["layer"] == 0],
    }
    save(label, record)
    return record


def desktop_typing(desktop: Desktop, delays: tuple[float, ...] = (0,)) -> None:
    """Hold ordinary desktop MCP typing to the same recipient as a JS turn.

    Each delay is how long the fixture waits after Return to move its focus.
    """
    marker = CONTROL / "redirect"
    with fixture("Repl") as pid, fixture("Cover", "full") as cover:
        owner, sibling = desktop.window(pid, "Repl 0"), desktop.window(pid, "Sibling 0")

        bring_forward("Repl", pid)
        shot = desktop.observe(owner)
        # The installed app owns its capture files. The projected field is
        # already in the image coordinates accepted by desktop_pointer.
        field = control(shot, "text", "Edit Repl")["bounds"]
        assert field["space"] == "stream_pixels" and field["width"] > 0 and field["height"] > 0
        desktop.call(
            "desktop_pointer",
            operation="click",
            expected_error=None,
            **appshot_action_fences(shot),
            x=field["x"] + 0.8 * field["width"],
            y=field["y"] + 0.5 * field["height"],
        )
        # A key event carries up to 20 characters, so this text needs several.
        text = " and typed in several parts by the desktop tool"
        value = "Repl original" + text
        shot = desktop.observe(owner)
        plain = plain_typing(desktop, "typing-plain", shot, cover, text)
        assert plain["error"] is None, plain
        assert plain["first"] == plain["final"] == expected_rows(0, value), plain
        assert plain["events"] and all(e["window"] == owner for e in plain["events"]), plain

        # The same focused editor now drops every key. Posting them all proves
        # nothing, so the result must be unknown and nothing may be repeated.
        text = " but none of these dropped words may ever reach an editor"
        shot = desktop.observe(owner)
        lost = plain_typing(desktop, "typing-plain-swallowed", shot, cover, text, "swallow")
        assert lost["error"] == "CuaActionOutcomeUnknown", lost
        assert lost["first"] == lost["final"] == expected_rows(0, value), lost
        segments = [text[i : i + 20] for i in range(0, len(text), 20)]
        assert [e.get("swallowed") for e in lost["events"]] == segments, lost
        caret = [f"{{{len(value)}, 0}}"]
        for event in lost["events"]:
            assert event["active"] and event["window"] == event["keyWindow"] == owner, lost
            assert event["before"] == event["after"] == event["field"] == len(value), lost
            assert event["selections"] == caret, lost
        # Both readbacks and nothing else, such as a key or click on the cover.
        assert [e.get("read") for e in lost["other"]] == ["Repl", "Repl"], lost
        assert all(e["selections"] == caret for e in lost["other"]), lost
        assert [w["title"] for w in lost["cover"]] == ["Cover 0"], lost
        assert lost["cover"] == plain["cover"] and lost["front"] == pid, lost

        # The stock one-line editor has a caret but supplies no proof that
        # there is just one selection. Even the prefix must be withheld.
        marker.write_text("0")
        try:
            refused = settled_typing(desktop, "typing-no-selection", owner, "a\nk")
        finally:
            marker.unlink()
        assert refused["error"] == "ActionUnsupportedForEnvironment", refused
        assert "single selection" in refused["result"]["message"], refused
        assert refused["before"] == refused["after"] == expected_rows(0, value), refused
        assert not refused["events"], refused

        expected = focus_multiline(0, value)
        # Settle and judge each case before starting any further input.
        for delay in delays:
            for route, front in (("hid", pid), ("process", cover)):
                bring_forward("Repl", pid)
                if front == cover:
                    bring_forward("Cover", cover)
                marker.write_text(str(delay))
                label = f"typing-redirect-{route}-{delay}"
                try:
                    record = settled_typing(desktop, label, owner, "\nk")
                finally:
                    marker.unlink()
                keys = [e for e in record["events"] if "typed" in e]
                moves = [e for e in record["events"] if "redirect" in e]
                # One Return on the original window: no suffix on either, no replay.
                assert [(e["typed"], e["window"]) for e in keys] == [("\r", owner)], record
                assert len(moves) == 1 and moves[0]["redirect"] == sibling, record
                assert moves[0]["uptime"] - keys[0]["uptime"] >= delay, record
                # An inactive application has no key window of its own to report.
                if front != cover:
                    assert moves[0]["keyBefore"] == owner, record
                    assert moves[0]["keyWindow"] == sibling, record
                assert record["before"] == record["after"] == expected, record
                assert record["error"] == "CuaActionOutcomeUnknown", record
                assert record["front"] == front, record

        # A sheet opened after the observation would take the keys.
        bring_forward("Repl", pid)
        shot = desktop.observe(owner)
        send_command(CONTROL / "Repl", "sheet")
        wait_for(lambda: len([w for w in sample()["windows"] if w["pid"] == pid]) == 3, "sheet")
        stale = plain_typing(desktop, "typing-plain-stale", shot, cover, "k", None)
        assert stale["error"] == "SnapshotStale", stale
        assert stale["first"] == stale["final"] == expected, stale
        assert '"key":' not in (EVIDENCE / "Repl.log").read_text()
        state = sample()
        assert state["buttons"] == state["modifiers"] == 0
    print("Desktop typing completed, stopped at each redirect and refused stale input", flush=True)


def multiline_typing(desktop: Desktop) -> None:
    """Return is an ordinary edit in a text view, so the suffix must follow it."""
    with fixture("Repl", "multiline") as pid:
        owner = desktop.window(pid, "Repl 0")
        bring_forward("Repl", pid)
        record = settled_typing(desktop, "typing-multiline", owner, " one\ntwo")
        sibling, main = expected_rows(0)
        # The caret starts inside the text and ends right after the suffix.
        assert record["before"] == [sibling, [*main, "start end", "{5, 0}"]], record
        assert record["after"] == [sibling, [*main, "start one\ntwo end", "{13, 0}"]], record
        assert record["error"] is None and record["front"] == pid, record
    print("Return and its suffix edited the original text view", flush=True)


def physical_replacement(desktop: Desktop, label: str, value: str, drop: str = "") -> Payload:
    """Replace the held editor's text once through the physical fallback.

    A `drop` makes that editor ignore Select All or the keys it names.
    """
    marker = CONTROL / "replacement-drop"
    with fixture("Repl", "replacement") as pid:
        owner = desktop.window(pid, "Repl 0")
        bring_forward("Repl", pid)
        marker.unlink(missing_ok=True)
        if drop:
            marker.write_text(drop)
        try:
            record = settled_typing(desktop, label, owner, value, replace="Multiline Repl")
        finally:
            marker.unlink(missing_ok=True)
        sibling, main = expected_rows(0)
        assert record["before"] == [sibling, [*main, "start end", "{5, 0}"]], record
        assert record["front"] == pid, record
        return record


def applied_before_reply(record: Payload) -> None:
    """The final segment reached the editor before the call returned."""
    applied = [e["uptime"] for e in record["events"] if "applied" in e]
    assert applied and max(applied) < record["returned"], record


def assert_delayed_select_all(record: Payload, expected_typed: str) -> None:
    """One delayed Select All covered the original text before the first replacement key."""
    edits = [e for e in record["events"] if "edit" in e]
    hold, release, selected, *keys = edits
    assert [e["edit"] for e in edits] == ["hold", "release", "selected", *["key"] * len(keys)]
    assert "".join(e["typed"] for e in keys) == expected_typed, record
    assert selected["uptime"] - hold["uptime"] >= 0.065, record

    # The focus click left one caret. Accessibility still reported it after
    # the chord ended, so success required waiting for the selection.
    caret = hold["selections"]
    assert len(caret) == 1 and caret[0].endswith(", 0}"), record
    assert release["selections"] == caret and set(release["reads"]) == set(caret), record
    assert hold["text"] == release["text"] == "start end", record
    for event in (selected, keys[0]):
        assert (event["text"], event["selections"]) == ("start end", ["{0, 9}"]), record


def multiline_replacement(desktop: Desktop) -> None:
    """A late Select All must cover the original text before any replacement key."""
    record = physical_replacement(desktop, "replacement-multiline", "one\ntwo")
    sibling, main = expected_rows(0)
    assert record["error"] is None and "CGEvent" in record["result"]["message"], record
    assert_delayed_select_all(record, "one\rtwo")
    applied_before_reply(record)
    assert record["after"] == [sibling, [*main, "one\ntwo", "{7, 0}"]], record
    print("Replacement waited for a late Select All and left the sibling alone", flush=True)


def checked_replacements(desktop: Desktop) -> None:
    """Plain, empty and final-segment replacements are confirmed, never repeated."""
    record = physical_replacement(desktop, "replacement-plain", "one two")
    sibling, main = expected_rows(0)
    assert record["error"] is None and "CGEvent" in record["result"]["message"], record
    assert_delayed_select_all(record, "one two")
    applied_before_reply(record)
    assert record["after"] == [sibling, [*main, "one two", "{7, 0}"]], record

    # Empty replacement deletes the selection after Select All settles.
    record = physical_replacement(desktop, "replacement-empty", "")
    assert record["error"] is None and "CGEvent" in record["result"]["message"], record
    assert_delayed_select_all(record, "\x7f")
    applied_before_reply(record)
    assert record["after"] == [sibling, [*main, "", "{0, 0}"]], record

    # Every key is ignored. Each was sent once and the result is unknown.
    record = physical_replacement(desktop, "replacement-plain-dropped", "plain words", "keys")
    assert record["error"] == "CuaActionOutcomeUnknown", record
    edits = [e["edit"] for e in record["events"] if "edit" in e]
    assert edits == ["hold", "release", "selected", "dropped"], record
    dropped = [e["typed"] for e in record["events"] if e.get("edit") == "dropped"]
    assert dropped == ["plain words"], record
    assert record["after"] == [sibling, [*main, "start end", "{0, 9}"]], record

    # Dropped Backspace on empty replacement reports unknown without retrying.
    record = physical_replacement(desktop, "replacement-empty-dropped", "", "keys")
    assert record["error"] == "CuaActionOutcomeUnknown", record
    edits = [e["edit"] for e in record["events"] if "edit" in e]
    assert edits == ["hold", "release", "selected", "dropped"], record
    dropped = [e["typed"] for e in record["events"] if e.get("edit") == "dropped"]
    assert dropped == ["\x7f"], record
    assert record["after"] == [sibling, [*main, "start end", "{0, 9}"]], record

    # The proven lines landed, the final segment did not.
    record = physical_replacement(
        desktop, "replacement-multiline-dropped", "one\ntwo", "after-return"
    )
    assert record["error"] == "CuaActionOutcomeUnknown", record
    keys = [(e["edit"], e["typed"]) for e in record["events"] if "typed" in e]
    assert keys == [("key", "one"), ("key", "\r"), ("dropped", "two")], record
    assert record["after"] == [sibling, [*main, "one\n", "{4, 0}"]], record

    # Select All never takes effect, so no replacement key is sent at all.
    record = physical_replacement(desktop, "replacement-no-select-all", "never", "select-all")
    assert record["error"] == "CuaActionOutcomeUnknown", record
    assert "Select All" in record["result"]["message"], record
    edits = [e["edit"] for e in record["events"] if "edit" in e]
    assert edits == ["ignored"], record
    assert record["after"][1][-2] == "start end", record
    print("Replacement confirmed delivered text and reported lost keys as unknown", flush=True)


def focus_owner(front: int, target: int, peer: int, cover: int | None) -> str:
    if front == target:
        return "fixture"
    if front == cover:
        return "controlled-cover"
    path = executable(front) if front > 1 else ""
    if front == peer and path == str(SERVICE):
        return "sky-service"
    # Identify only the system presenter. The contents and cause of a
    # reminder require separate observation in the guest.
    if (
        path
        == "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter"
    ):
        return "system-prompt"
    return "unknown"


def checkpoint(
    phase: str, target: int, peer: int, *, cover: int | None = None, **facts: Any
) -> Payload:
    state = sample()
    front = state["front"]
    event = {
        "time": time.monotonic(),
        "phase": phase,
        "peer": peer,
        "target": target,
        "front": front,
        "owner": focus_owner(front, target, peer, cover),
        "pointer": state.get("pointer"),
        "buttons": state["buttons"],
        "modifiers": state["modifiers"],
        **facts,
    }
    try:
        rows = fixture_rows()
        event["counts"] = [int(row[1]) for row in rows]
        event["initial_state"] = rows == expected_rows(0)
        event["socket_peer"] = service_pid()
        event["verified"] = event["socket_peer"] == peer and executable(peer) == str(SERVICE)
    finally:
        with (EVIDENCE / "permissions.jsonl").open("a") as stream:
            print(json.dumps(event), file=stream)
    return event


def screen_only(cell: Cell, pid: int, peer: int, *, steal_focus: bool) -> None:
    initial = checkpoint("before-capture", pid, peer)
    assert initial["verified"], initial
    shot = cell(
        "Image only",
        f"show(await {CAPTURE}.then(image=>shot=image,e=>({{error:e.code}})))",
    )
    width = shot.get("image", {}).get("dimensions", {}).get("width")
    before = checkpoint(
        "before-key", pid, peer, width=width, ax=shot.get("ax_status"), error=shot.get("error")
    )
    assert before["verified"] and width == WIDTH and before["ax"] == "unavailable", before
    status = shot["appshot"]["observation"]
    assert status["reuse"] == "read_only" and status["confidence"] == "unverified", status
    assert "semantics_unavailable" in status["causes"], status
    code = cell(
        "Denied key",
        """show(await sky.press_key({observation:shot.observation,key:'k'})
            .then(()=> 'sent', e=>e.code))""",
    )
    press = cell(
        "Denied indexed press",
        """show(await sky.press({observation:shot.observation,element_index:0})
            .then(()=> 'sent', e=>e.code))""",
    )
    immediate = checkpoint("key-returned", pid, peer, key=code, press=press)
    assert press == "PermissionRequired", press
    with fixture("Cover") if steal_focus else nullcontext() as cover:
        if cover is not None:
            bring_forward("Cover", cover)
        time.sleep(0.5)
        after = checkpoint("settled", pid, peer, cover=cover, key=code)
    assert code == "PermissionRequired", code
    for event in (initial, before, immediate, after):
        assert event["verified"] and event["initial_state"], event
        assert event["front"] == pid, event
        assert event["pointer"] is not None and event["pointer"] == initial["pointer"], event
        assert event["modifiers"] == event["buttons"] == 0, event
    print("Verified installed image-only capture and denied key", flush=True)


def run_cua(suite: str, *, steal_focus: bool = False) -> None:
    install()
    restart_service()
    try:
        peer = None
        if suite == "cua":
            peer = start_service(suite)
            env = environment()
            with closing(installed_client(env)) as client:
                desktop = Desktop(client, env)
                assert service_pid() == peer
                desktop_typing(desktop, delays=(0, 0.12))
                multiline_typing(desktop)
                multiline_replacement(desktop)
                checked_replacements(desktop)
                assert service_pid() == peer
        launcher = LAUNCHER.parent / "node_repl"
        assert launcher.resolve() == INSTALL / "bin/node_repl"
        with (
            fixture("Repl") as pid,
            installed_repl(launcher, INSTALL / "bin/node", RUNTIME, environment()) as cell,
        ):
            if peer is None:
                peer = start_service(suite, pid)
            bring_forward("Repl", pid)
            windows = cell(
                "Find fixture",
                """
                const {sky}=await import('@heliasar/sky-cua');
                const show = value => nodeRepl.write(JSON.stringify(value));
                let shot;
                const app = (await sky.list_apps()).find(a=>a.pid===PID);
                show(app.windows);
            """.replace("PID", str(pid)),
            )
            assert len(windows) == 2, windows
            actual = {
                w["title"]: w["id"]
                for w in sample()["windows"]
                if w["pid"] == pid and w["layer"] == 0
            }
            owner, sibling = actual["Repl 0"], actual["Sibling 0"]
            assert {int(w["window_id"]) for w in windows} == {owner, sibling}
            assert cell(
                "Select exact window",
                f"""
                const chosen=app.windows.find(w=>w.window_id==='{owner}');
                const target=chosen;
                show({{pid:chosen.pid,window_id:chosen.window_id}});
            """,
            ) == {"pid": pid, "window_id": str(owner)}
            readback(0)
            if suite == "cua-denied":
                code = cell(
                    "Denied capture", f"show(await {CAPTURE}.then(()=> 'captured',e=>e.code))"
                )
                denied = checkpoint("capture-denied", pid, peer, capture=code)
                assert denied["verified"] and denied["initial_state"], denied
                assert code == "PermissionRequired", code
                readback(0)
                print("Verified installed capture denial", flush=True)
                return
            if suite == "cua-screen-only":
                screen_only(cell, pid, peer, steal_focus=steal_focus)
                return
            # Start away from the button even on a reused guest. Verify the
            # projected position independently before testing covered input.
            origin = capture(cell, "move-start")
            bounds = origin["appshot"]["bounds"]
            pointer, pixels = coordinates(
                bounds, bounds, WIDTH, origin["image"]["dimensions"]["height"], offset=(0.8, 0.25)
            )
            action(cell, "move", **pixels)
            observed = sample()
            assert observed["front"] == pid
            assert all(abs(a - b) < 2 for a, b in zip(pointer, observed["pointer"], strict=True))
            with fixture("Cover", "full", str(pid)) as cover:
                bring_forward("Cover", cover)
                covered(cell, pid, cover, owner, sibling)
                drags(cell, owner)
                edit_and_recover(cell, pid, owner, peer)
                foreground(cell, pid, owner, cover)
                queued_cancellation(cell, owner)
                redirected_typing(cell, pid, owner, sibling)
    finally:
        cleanup_service(RUNTIME / "service.sock", SERVICE)
