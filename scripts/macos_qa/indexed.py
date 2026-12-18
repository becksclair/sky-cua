"""Installed Darwin JS single controls with a separate AppKit effect ledger."""

from __future__ import annotations

import json
import socket
import time
from contextlib import closing
from dataclasses import dataclass

from live_desktop_smoke import appshot_action_fences
from macos_qa import presence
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
from macos_qa.appshot import rpc
from macos_qa.cua import start_service
from macos_qa.delivery import (
    Desktop,
    Payload,
    control,
    coordinates,
    fixture_order,
    save,
    verify_trace,
)
from macos_qa.gestures import verify_sampling
from macos_qa.overlay import lines
from macos_qa.packaging import Cell, installed_repl
from macos_qa.probes import (
    CONTROL,
    EVIDENCE,
    Results,
    bring_forward,
    fixture,
    process,
    sample,
    wait_for,
)

UNKNOWN = "SKY_CUA_ACTION_OUTCOME_UNKNOWN"
UNSUPPORTED = "ActionUnsupportedForEnvironment"
STRICT = "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE"
TEXT = "a😀e\u0301\nz"


def command(op: str) -> None:
    marker = CONTROL / "Indexed"
    assert not marker.exists(), "Fixture did not finish its previous command"
    tmp = CONTROL / "send"
    tmp.write_text(op)
    tmp.replace(marker)
    wait_for(lambda: not marker.exists(), op)


def state(op: str = "read") -> Payload:
    command(op)
    return json.loads((CONTROL / "state").read_bytes())


def events() -> list[Payload]:
    return lines(EVIDENCE / "Indexed.log")


def target(rows: list[Payload], kind: str) -> Payload:
    if kind == "button":
        buttons = [e for e in rows if e.get("name") == "Seven" and e["role"] == "button"]
        assert len(buttons) == 2, buttons
        return max(buttons, key=lambda e: e["bounds"]["x"])
    if kind == "editor":
        editors = [e for e in rows if e.get("value") == TEXT]
        assert len(editors) == 2, editors
        return max(editors, key=lambda e: e["bounds"]["y"])
    role = {"Protected": "text", "Private editor": "text", "Custom": "group"}.get(kind, "button")
    return control({"elements": rows}, role, kind)


def verify_events(rows: list[Payload], window: int, expected: str | None, tag: int = 1) -> None:
    actual = [(row["window"], row["tag"], row["event"]) for row in rows]
    assert actual == (
        [(window, 0 if expected == "range" else tag, expected)] if expected else []
    ), actual


@dataclass
class Scene:
    desktop: Desktop
    cell: Cell
    owner: int
    sibling: int
    cover: int
    report: Results

    def observe(self, label: str) -> Payload:
        shot = self.cell(
            label,
            """shot=await sky.get_app_state({target,request_id:'check'});
           show({projection:shot.appshot.semantic_projection,frame:shot.appshot.bounds,
                 size:shot.image.dimensions})""",
        )
        if label != "sensitive" and not label.startswith("value-"):
            save(label + "-observed", shot)
        return shot

    def js(self, label: str, method: str, **fields: object) -> Payload:
        return self.cell(
            label,
            f"""show(await sky.{method}({{observation:shot.observation,
          ...{json.dumps(fields)}}}).catch(e=>({{code:e.code,message:e.message,retry:e.retry}})))""",
        )

    def primary_range(self, case: str) -> None:
        command("reset")
        command(case)
        field = control(self.observe(case)["projection"], "text", "Primary range")
        disjoint = case in {"primary-disjoint", "list-before"}
        if disjoint:
            command("hide-secondary")
        before = state("primary-state")
        n = len(events())
        result = self.js(
            case, "select_text", element_index=field["element_index"], offset=1, length=2
        )
        time.sleep(0.2)
        after = state("primary-state")
        rows = events()[n:]
        save(case, {"before": before, "after": after, "events": rows, "outcome": result})

        # The primary range is readable even when the editor cannot prove it is unique.
        assert field["text"]["selections"] == [{"start_offset": 5, "end_offset": 6}]
        assert field["text"]["caret_offset"] == 6 and "set_value" in field["semantic_actions"]
        assert ("select_text" in field["semantic_actions"]) == case.startswith("list-")
        expected = [[5, 1], [8, 1]] if disjoint else [[5, 1]]
        assert before == {"focused": True, "unchanged": True, "ranges": expected}
        if case in {"list-valid", "list-after"}:
            verify_events(rows, self.owner, "range")
            if case == "list-after":
                assert result["code"] == UNKNOWN and result["retry"] == "never", result
                expected = [[1, 2], [8, 1]]
            else:
                assert result["success"], result
                expected = [[1, 2]]
        else:
            verify_events(rows, self.owner, None)
            assert result["code"] == UNSUPPORTED and result["retry"] == "never", result
        assert after == {**before, "ranges": expected}

    def set_value(self, case: str, error: str | None) -> None:
        command("reset")
        command("empty")
        hidden = case in {"value-protected", "value-unprotected"}
        if hidden:
            command("guard-value")
        slider = case == "value-slider"
        shot = self.observe(case)["projection"]
        field = control(shot, "slider", "Level") if slider else control(shot, "text", "Value test")
        offered = "set_value" in field["semantic_actions"]
        assert offered == (not hidden)
        if hidden:
            assert field.get("value") is None and field["text"]["content_suppressed"]
        if case == "value-unprotected":
            command("unguard-value")
        if case == "value-changed":
            command("guard-value")
        if case == "value-focus":
            command("guard-focus")
        if case == "value-late":
            command("delay-write")
        if case == "value-deferred":
            command("publish-later")
        before = state("value-state")
        result = self.js(
            case,
            "set_value",
            element_index=field["element_index"],
            value="75" if slider else "test",
        )
        after = state("value-state")
        save(case, {"offered": offered, "before": before, "after": after, "outcome": result})
        assert before["empty"] and before["otherFocused"] and not any(before["writes"])
        assert before["protected"] == (case in {"value-protected", "value-changed"})
        if error:
            assert result["code"] == error and result["retry"] == "never", result
            if case == "value-late":
                assert after["matched"] and after["writes"] == [0, 0, 1, 0]
                assert after["clicks"] == 0 and after["focusWrites"] == 1
                return
            assert after["empty"] and not any(after["writes"])
            if case == "value-focus":
                assert after["protected"] and after["focusWrites"] == 1
            else:
                assert before == after
        elif slider:
            assert result["success"] and after == {**before, "slider": True}
        else:
            assert result["success"] and after["matched"] and after["writes"] == [0, 0, 1, 0]

    def mcp_value(self, case: str) -> None:
        command("reset")
        setup, name, error = {
            "timeout": ("empty", "Value test", "DesktopRequestDeadlineExceeded"),
            "noop": ("seed", "Value test", "CuaActionOutcomeUnknown"),
            "withdraw": ("field", "Clear field", None),
        }[case]
        command(setup)
        shot = self.desktop.observe(self.owner)
        field = control(shot, "text", name)
        assert "set_value" in field["semantic_actions"]
        before = state("value-state")
        assert before["empty"] == (case == "timeout")
        assert before["otherFocused"] and not before["protected"]
        command(case)
        result = self.desktop.call(
            "desktop_set_value",
            expected_error=error,
            **appshot_action_fences(shot),
            element_index=field["element_index"],
            value="",
        )
        time.sleep(1)
        after = state("value-state")
        save(f"mcp-value-{case}", {"before": before, "after": after, "outcome": result})
        if case == "timeout":
            assert after == {**before, "delayed": 1}
        elif case == "noop":
            assert before["matched"] and after == {
                **before,
                "focusWrites": 1,
                "otherFocused": False,
            }
        else:
            assert "CGEvent" in result["message"] and after["fieldClicks"] == 1
            assert after["clears"] == after["deletes"] == 1
            assert before["fieldSeeded"] and after["fieldEmpty"]
            assert not any(after["writes"]) and after["matched"] and not after["otherFocused"]

    def covered(self, pid: int) -> None:
        bring_forward("Indexed", pid, "peer")
        bring_forward("Shield", self.cover)
        time.sleep(1)
        first = state()["frontBundle"]
        self.observe("first-use")
        observed = state()["frontBundle"]
        self.desktop.call("session_presence", operation="release")
        save(
            "first-use-focus",
            {"before": first, "observed": observed, "released": state()["frontBundle"]},
        )

        # No fixture activation from this baseline through the last strict sample.
        bring_forward("Shield", self.cover)
        time.sleep(1)
        baseline = time.time()
        shot = self.observe("covered")
        button = target(shot["projection"]["elements"], "button")
        point, _ = coordinates(
            shot["frame"], button["bounds"], shot["size"]["width"], shot["size"]["height"]
        )
        self.desktop.call("session_presence", operation="release")
        presence.record("before", service_pid(), [])
        endpoint = RUNTIME / "service.sock"
        cursor = rpc(endpoint, "agent_cursor_status")
        assert cursor["type"] == "agent_cursor_status", cursor
        before = sample(*point)
        save("setup", {"before": before, "cursor": cursor})
        assert before["hit"] == before["front"] == self.cover
        stack = fixture_order(before, self.cover, self.sibling, self.owner)
        start = time.time()
        n = len(events())
        refusals = []
        for method, fields in [
            ("press", {}),
            ("perform_action", {"action": "show_menu"}),
            ("select_text", {"offset": 0, "length": 0}),
        ]:
            result = self.js(
                "strict",
                method,
                element_index=button["element_index"],
                background_only=True,
                **fields,
            )
            refusals.append({"method": method, "code": result["code"], "retry": result["retry"]})
            assert result["code"] == STRICT and result["retry"] == "never", result
        returned = time.time()
        time.sleep(2.2)
        presence.record("after", service_pid(), [])
        cursor_after = rpc(endpoint, "agent_cursor_status")
        shield = lines(EVIDENCE / "Shield.log")
        ticks = [row for row in shield if "order" in row]
        ticks = [
            next(row for row in reversed(ticks) if row["time"] <= baseline),
            *(row for row in ticks if row["time"] > baseline),
        ]
        save(
            "strict",
            {
                "refusals": refusals,
                "cursor": cursor,
                "cursor_after": cursor_after,
                "order": stack,
                "order_after": ticks[-1]["order"],
                "ticks": ticks,
                "baseline": baseline,
                "start": start,
                "returned": returned,
            },
        )
        assert cursor == cursor_after
        verify_sampling(ticks, ticks[0]["time"], returned)
        verify_trace(ticks, stack, before["pointer"], returned=returned, settling=returned + 2)
        assert all(
            t["buttons"] == 0 and t["key"] == stack[0] and t["front"] == self.cover for t in ticks
        )
        assert not [r for r in shield if "order" not in r and r["time"] >= baseline]
        verify_events(events()[n:], self.owner, None)
        self.report.record("strict", "Three refusals, zero callbacks, stable cover and pointer")
        result = self.js("covered", "press", element_index=button["element_index"])
        assert result["success"], result
        time.sleep(0.3)
        verify_events(events()[n:], self.owner, "press")
        assert not [
            r for r in lines(EVIDENCE / "Shield.log") if "input" in r and r["time"] >= start
        ]
        save("covered", {"before": before, "after": sample(*point), "events": events()[n:]})
        self.report.record("covered", "One callback on second identical button")

    def mcp(self, menu: bool) -> None:
        shot = self.desktop.observe(self.owner)
        button = target(shot["elements"], "button")
        index = button["element_index"]
        before = sample(0, 0)
        if not menu:
            assert before["front"] == self.cover
            fixture_order(before, self.cover, self.sibling, self.owner)
        n = len(events())
        self.desktop.call(
            "desktop_action",
            element_index=index,
            **appshot_action_fences(shot),
            **(
                {"operation": "perform_action", "action_name": "AXShowMenu"}
                if menu
                else {"operation": "activate"}
            ),
        )
        time.sleep(0.5)
        verify_events(events()[n:], self.owner, "menu" if menu else "press")
        label = "mcp-menu" if menu else "mcp-press"
        save(label, {"before": before, "after": sample(0, 0), "events": events()[n:]})
        self.report.record(label, "One intended callback")

    def interrupt(self, pid: int, *, disconnect: bool) -> None:
        command("reset")
        marker = CONTROL / "callback"
        marker.unlink(missing_ok=True)
        endpoint = RUNTIME / "service.sock"
        label = "reader-loss" if disconnect else "cancel-after-callback"
        window = {"pid": pid, "window_id": str(self.owner)}
        context = {"session_id": "indexed", "turn_id": label}
        shot = None
        if disconnect:
            response = rpc(
                endpoint,
                "mac_appshot",
                target=window,
                request_id=label,
                context=context,
                frontmost=False,
                flags={"include_ax_text": True},
            )
            shot = response["result"]["appshot"]
            elements = shot["semantic_projection"]["elements"]
        else:
            elements = self.observe(label)["projection"]["elements"]
        index = target(elements, "button")["element_index"]
        command("delay")
        n = len(events())
        if disconnect:
            assert shot is not None
            frame = {
                "type": "mac_action",
                "window": window,
                "context": {**context, "appshot_id": shot["appshot_id"]},
                "snapshot_id": shot["action_snapshot"]["snapshot_id"],
                "operation": {"kind": "press", "element_index": index},
                "post_action_sleep_ms": 0,
            }
            with socket.socket(socket.AF_UNIX) as stream:
                stream.connect(str(endpoint))
                stream.sendall(json.dumps(frame).encode() + b"\n")
                wait_for(marker.exists, label)
        else:
            self.cell(
                label,
                f"await sky.press({{observation:shot.observation,element_index:{index}}})",
                cancel_when=lambda _: wait_for(marker.exists, label),
            )
        time.sleep(2)
        save(label, {"events": events()[n:]})
        verify_events(events()[n:], self.owner, "press")
        self.report.record(label, "One callback and no replay after interruption")

    def exercise(
        self, case: str, kind: str, expected: str | None, error: str | None = None, **fields: object
    ) -> None:
        command("reset")
        if case == "sheet":
            command("sheet")
            time.sleep(0.5)
        if case in {"identified", "sensitive", "deferred", "deferred-wrong", "deferred-redirect"}:
            command(case)
        shot = self.observe(case)
        selected = target(shot["projection"]["elements"], kind)
        index = selected["element_index"]
        method = (
            "perform_action"
            if "action" in fields
            else "select_text"
            if "offset" in fields
            else "press"
        )
        if kind == "Details":
            parent = shot["projection"]["elements"][selected["parent_index"]]
            if parent["role"] == "custom":
                parent = shot["projection"]["elements"][parent["parent_index"]]
            assert parent["role"] == "list_item", parent
            if case == "recycle":
                assert parent["name"] == "Record" and state()["record"] == 10
                command(case)
            else:
                assert parent["name"] == "Record B"
            assert state()["record"] == 11
        elif case in {
            "disable",
            "reuse",
            "redirect",
            "replace",
            "drift",
            "normalize",
            "wrong-range",
            "delay",
        }:
            command(case)
        elif case == "superseded":
            self.desktop.observe(self.sibling)
        elif case == "sheet":
            original = state()["sheet"]
            command("dismiss")
            time.sleep(0.5)
            command("sheet")
            time.sleep(0.5)
            assert original != state()["sheet"]
        before = state()
        range_fault = case.startswith(("move-", "contradict-"))
        if range_fault or case in {"protect-during", "window-during", "deferred-window"}:
            command(case)
        n = len(events())
        if case == "cancel":
            result = self.cell(
                case,
                f"""show(await sky.press({{observation:shot.observation,
                element_index:{index}}},{{signal:AbortSignal.abort()}}).catch(e=>({{code:e.code,retry:e.retry}})))""",
            )
        else:
            result = self.js(case, method, element_index=index, **fields)
        time.sleep({"delay": 1.9, "menu": 0.6}.get(case, 0.2))
        after = state()
        rows = events()[n:]
        save(case, {"before": before, "after": after, "events": rows, "outcome": result})
        if case == "sheet":
            command("dismiss")
            time.sleep(0.4)
        if error:
            assert result["code"] == error and result["retry"] == "never", result
        else:
            assert result["success"], result
        verify_events(rows, self.owner, expected, {"Details": 11, "Adjust": 2}.get(kind, 1))
        if case == "protect-during":
            assert not before["sensitive"] and after["sensitive"]
        if case in {"window-during", "deferred-window"}:
            assert before["sameEditor"] and after["sameEditor"]
            assert not before["changedWindow"] and after["changedWindow"] == self.sibling
            assert after["changedReads"] > 0
        if case == "sensitive":
            assert before["sensitive"] and after["sensitive"]
            assert selected.get("value") is None and selected["text"]["content_suppressed"]
            assert selected["text"].get("content") is None
            assert "select_text" not in selected["semantic_actions"]
        if case == "reuse":
            new = self.observe("reused")["projection"]["elements"]
            assert target(new, "%")["element_index"] == index
        assert before["secure"] and after["secure"] and before["texts"] == after["texts"]
        ranges = before["ranges"].copy()
        assert -1 not in before["texts"]
        if case == "deferred-redirect":
            assert not before["redirected"] and after["redirected"]
        if case == "wrong-range":
            ranges[2] = [3, 2]
        elif case == "deferred-wrong":
            ranges[2] = [3, 4]
        elif expected == "range" and (
            not error or case in {"deferred-redirect", "deferred-window"}
        ):
            ranges[2] = [fields["offset"], fields["length"]]
        if range_fault:
            assert "select_text" in selected["semantic_actions"] and not before["rangeReads"]
            original = [1, 2] if case.endswith("-after") else [0, 0]
            assert after["rangeReads"] == [original]
            ranges[2] = [7, 0] if case.startswith("move-") else original
        assert ranges == after["ranges"], after


def run_indexed() -> None:
    install()
    restart_service()
    env = environment()
    env["SKY_CUA_PRESENCE_ENABLED"] = "1"
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed service")
        assert start_service("cua") == peer
        with (
            closing(installed_client(env)) as client,
            installed_repl(
                LAUNCHER.parent / "node_repl", INSTALL / "bin/node", RUNTIME, env
            ) as cell,
            fixture("Indexed", binary="Indexed") as pid,
            fixture("Shield", str(pid), binary="Background") as shield,
        ):
            desktop = Desktop(client, env)
            owner = desktop.window(pid, "Keypad")
            scene = Scene(desktop, cell, owner, desktop.window(pid, "Sibling"), shield, Results())
            assert cell(
                "Discover",
                f"""const {{sky}}=await import('@heliasar/sky-cua');
                const show = v=>nodeRepl.write(JSON.stringify(v)); let shot;
                const target={{pid:{pid},window_id:'{owner}'}};
                show((await sky.list_apps()).some(a=>a.pid===target.pid && a.windows.some(w=>w.window_id===target.window_id)))""",
            )
            bring_forward("Indexed", pid)

            def run(
                case: str,
                kind: str,
                expected: str | None,
                error: str | None = None,
                **fields: object,
            ) -> None:
                scene.report.check(
                    case, lambda: scene.exercise(case, kind, expected, error, **fields)
                )

            def check_plain() -> None:
                field = control(scene.observe("plain")["projection"], "text", "Ordinary")
                assert field.get("value") == "example" and "password" not in field["state_flags"]
                assert "set_value" in field["semantic_actions"]

            scene.report.check("plain", check_plain)
            for case, error in (
                ("value-protected", UNSUPPORTED),
                ("value-unprotected", UNSUPPORTED),
                ("value-changed", "SnapshotStale"),
                ("value-focus", UNKNOWN),
                ("value-late", UNKNOWN),
                ("value-deferred", None),
                ("value-plain", None),
                ("value-slider", None),
            ):
                scene.report.check(
                    case, lambda case=case, error=error: scene.set_value(case, error)
                )
            for case in (
                "primary-single",
                "primary-disjoint",
                "primary-after",
                "list-valid",
                "list-before",
                "list-after",
            ):
                scene.report.check(case, lambda case=case: scene.primary_range(case))
            run("emoji", "editor", "range", offset=1, length=2)
            run("multiline", "editor", "range", offset=3, length=4)
            run("caret", "editor", "range", offset=7, length=0)
            run("split-emoji", "editor", None, "InvalidRequest", offset=2, length=0)
            run("split-accent", "editor", None, "InvalidRequest", offset=3, length=1)
            run("past-end", "editor", None, "InvalidRequest", offset=7, length=1)
            for case in ("drift", "replace", "redirect"):
                run(case, "editor", None, "SnapshotStale", offset=1, length=2)
            run("normalize", "editor", "range", UNKNOWN, offset=1, length=2)
            run("wrong-range", "editor", "range", UNKNOWN, offset=1, length=2)
            run("deferred", "editor", "range", offset=1, length=2)
            run("deferred-wrong", "editor", "range", UNKNOWN, offset=1, length=2)
            run("deferred-redirect", "editor", "range", UNKNOWN, offset=1, length=2)
            run("deferred-window", "editor", "range", UNKNOWN, offset=1, length=2)
            run("window-during", "editor", None, "SnapshotStale", offset=1, length=2)
            for fault in ("contradict", "move"):
                run(f"{fault}-before", "editor", None, "SnapshotStale", offset=1, length=2)
                run(f"{fault}-after", "editor", "range", UNKNOWN, offset=1, length=2)
            run("protected", "Protected", None, UNSUPPORTED, offset=0, length=1)
            run("sensitive", "Private editor", None, UNSUPPORTED, offset=1, length=2)
            run("protect-during", "editor", None, "SnapshotStale", offset=1, length=2)
            run("unsupported", "Custom", None, UNSUPPORTED)
            for action in ("pick", "increment", "decrement"):
                run(action, "Adjust", action, action=action)
            run("not-offered", "button", None, UNSUPPORTED, action="increment")
            run("disable", "button", None, UNSUPPORTED)
            run("reuse", "button", None, "SnapshotStale")
            run("recycle", "Details", None, "SnapshotStale")
            run("identified", "Details", "press")
            run("sheet", "Sheet key", None, "SnapshotStale")
            run("superseded", "button", None, "SnapshotStale")
            run("cancel", "button", None, "SKY_CUA_TURN_CANCELLED")
            run("delay", "button", "press", UNKNOWN)
            scene.report.check("reader-loss", lambda: scene.interrupt(pid, disconnect=True))
            command("reset")
            # Compare the entire cursor status before MCP starts overlay rendering.
            scene.report.check("covered-check", lambda: scene.covered(pid))
            if scene.report.results["covered-check"] == "PASS":
                scene.report.check("mcp-press", lambda: scene.mcp(False))
            bring_forward("Indexed", pid)
            run("menu", "button", "menu", action="show_menu")
            command("reset")
            scene.report.check("mcp-menu", lambda: scene.mcp(True))
            for case in ("timeout", "noop", "withdraw"):
                scene.report.check(f"mcp-value-{case}", lambda case=case: scene.mcp_value(case))
            command("reset")
            scene.interrupt(pid, disconnect=False)
            assert service_pid() == peer
            failures = {k: v for k, v in scene.report.results.items() if v.startswith("FAIL")}
            assert not failures, failures
