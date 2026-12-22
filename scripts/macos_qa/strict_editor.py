"""Observe editor callbacks independently of the installed action response."""

import json
import subprocess
import time
from functools import partial

from macos_qa.delivery import Desktop, Payload, control, save, window_state
from macos_qa.packaging import Cell
from macos_qa.probes import (
    BUILD,
    CONTROL,
    Results,
    bring_forward,
    fixture,
    sample,
    stable_target,
    wait_for,
)
from macos_qa.shortcuts import configure, editor_effects
from macos_qa.strict_sessions import REFUSAL, Session


def editor_keys(desktop: Desktop, cell: Cell, report: Results) -> None:
    with fixture("Shortcuts") as pid, fixture("Shield", str(pid), binary="Background") as shield:
        target = desktop.window(pid, "Editor ")
        session = Session(
            desktop,
            cell,
            target,
            desktop.window(pid, "Peer "),
            desktop.window(shield, "Shield"),
            pid,
            shield,
        )
        (CONTROL / "shield-pid").write_text(str(shield))
        # First capture on a new guest can bring Notification Center forward.
        # Discard its fences before setting up the first foreground reference.
        desktop.observe(target)
        desktop.call("session_presence", operation="release")
        time.sleep(5)
        assert not editor_effects()

        for caller in ("mcp", "js"):
            for key, destination in (
                ("cmd+a", [0, 9]),
                ("cmd+down", [9, 0]),
                ("cmd+up", [0, 0]),
                ("ctrl+a", [0, 0]),
            ):
                for mode in ("foreground", "ordinary", "strict"):
                    foreground = mode == "foreground"
                    strict = mode == "strict"
                    configure("reset")
                    if foreground:
                        bring_forward("Shortcuts", pid)
                    else:
                        bring_forward("Shield", shield)
                    time.sleep(0.5)
                    if caller == "mcp" and foreground and key == "cmd+a":
                        bounds = next(w["bounds"] for w in sample()["windows"] if w["id"] == target)
                        stable_target(
                            pid,
                            bounds["X"] + bounds["Width"] / 2,
                            bounds["Y"] + bounds["Height"] / 3,
                        )
                        assert not editor_effects()
                    if key == "cmd+up":
                        configure("multiline")
                    label = f"{caller}-{mode}-{key}"
                    shot = session.observe(caller, label)
                    record = session.action(
                        caller,
                        label,
                        shot,
                        "desktop_keyboard",
                        "press_key",
                        strict=strict,
                        mcp={"operation": "press_key", "key": key},
                        js={"key": key},
                    )
                    effects = [e for e in editor_effects() if e["time"] >= record["start"]]
                    assert len(effects) == 1
                    event = effects[0]
                    assert event["window"] == target and event["editor"] == "Editor"
                    expected_text = "one 🌙\ntwo\nthree" if key == "cmd+up" else "sky🌙text"
                    assert event["range"] == destination and event["text"] == expected_text
                    assert event["front"] == (pid if foreground else shield)
                    assert event["pointer"] == record["before"]["pointer"]
                    if not foreground:
                        check_callback(session, record, event)
                        if caller == "mcp":
                            assert any(
                                d["code"] == "ShortcutEffectVerified"
                                for d in record["result"]["diagnostics"]
                            )
                    report.record(label, "ONE VERIFIED SELECTION")
            for key in ("cmd+a", "cmd+down", "cmd+up", "ctrl+a"):
                configure("reset")
                label = f"{caller}-cancel-{key}"
                shot = session.observe(caller, label)
                delay = CONTROL / "delay"
                delay.write_text("interrupt")
                try:
                    record = session.action(
                        caller,
                        label,
                        shot,
                        "desktop_keyboard",
                        "press_key",
                        strict=True,
                        mcp={"operation": "press_key", "key": key},
                        js={"key": key},
                        expected="CuaActionOutcomeUnknown"
                        if caller == "mcp"
                        else "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                        interrupt=CONTROL / "selection-started",
                    )
                finally:
                    delay.unlink()
                assert "could not be verified" not in record["result"]["message"]
                events = [e for e in editor_effects() if e["time"] >= record["start"]]
                assert len(events) == 1 and events[0]["shieldKey"] and events[0]["window"] == target
                assert events[0]["editor"] == "Editor"
                if key != "ctrl+a":
                    assert events[0]["action"] == "select"
                else:
                    assert events[0]["range"] == [0, 0]
                check_callback(session, record, events[0])
                report.record(label, "ONE SELECTION, NO REPLAY")
            for key, change, after in (
                ("cmd+a", "disable", False),
                ("cmd+a", "select-missing", False),
                ("cmd+a", "duplicate", False),
                ("cmd+down", "end-custom", False),
                ("cmd+down", "selected", False),
                ("cmd+down", "large", False),
                ("ctrl+a", "selected", False),
                ("cmd+up", "start-missing", False),
                ("cmd+up", "protected", False),
                ("cmd+up", "start-modifier", True),
                ("cmd+a", "focus", True),
                ("ctrl+a", "custom", False),
            ):
                label = f"{caller}-strict-{key}-{change}"
                configure("reset")
                if not after:
                    configure(change)
                shot = session.observe(caller, label)
                if after:
                    configure(change)
                expected = "SnapshotStale" if after else REFUSAL
                record = session.action(
                    caller,
                    label,
                    shot,
                    "desktop_keyboard",
                    "press_key",
                    strict=True,
                    mcp={"operation": "press_key", "key": key},
                    js={"key": key},
                    expected=expected,
                )
                assert not [e for e in editor_effects() if e["time"] >= record["start"]]
                report.record(label, "REFUSED, NO CALLBACK")

            for key, case in (
                ("cmd+a", "select-missing"),
                ("cmd+down", "selected"),
                ("cmd+up", "start-missing"),
                ("ctrl+a", "selected"),
            ):
                configure("reset")
                configure(case)
                bring_forward("Shield", shield)
                time.sleep(0.35)
                label = f"{caller}-fallback-{key}"
                shot = session.observe(caller, label)
                record = session.action(
                    caller,
                    label,
                    shot,
                    "desktop_keyboard",
                    "press_key",
                    strict=False,
                    mcp={"operation": "press_key", "key": key},
                    js={"key": key},
                )
                assert record["before"]["front"] == shield and record["after"]["front"] == pid
                events = [e for e in editor_effects() if e["time"] >= record["start"]]
                assert events and all(e["window"] == target and e["front"] == pid for e in events)
                report.record(label, "ORDINARY FOREGROUND FALLBACK")

        for caller in ("mcp", "js"):
            report.check(f"{caller}-ctrl-getter", partial(ctrl_redirect, session, caller))
            for key in ("cmd+a", "ctrl+a"):
                for mode in ("protect", "protect-on-read"):
                    label = f"{caller}-{key}-{mode}"
                    report.check(
                        label, partial(protected_editor, session, caller, key, mode, label)
                    )

        # A foreground shortcut goes through ordinary key delivery after
        # the shortcut candidate has declined the background route.
        for caller in ("mcp", "js"):
            for key in ("cmd+a", "ctrl+a", "cmd+up", "cmd+down"):
                label = f"{caller}-{key}-foreground-guard"
                report.check(
                    label, partial(protected_editor, session, caller, key, "foreground", label)
                )

        configure("reset")
        bring_forward("Shortcuts", pid)
        configure("web")
        check_web_caret()
        # WebKit builds its Accessibility tree only after the first read.
        wait_for(
            lambda: any(e.get("name") == "Web editor" for e in desktop.observe(target)["elements"]),
            "WebKit Accessibility tree",
        )
        desktop.call("session_presence", operation="release")
        bring_forward("Shield", shield)
        time.sleep(0.5)
        for caller in ("mcp", "js"):
            label = f"{caller}-webkit-refusal"
            shot = session.observe(caller, label)
            if caller == "mcp":
                control(shot, "text", "Web editor")
            # This proves a covered refusal, not which guard stopped the request.
            flag = json.loads(
                subprocess.check_output(
                    [BUILD / "Shortcuts", "web-protection", str(pid), str(target)], timeout=4
                )
            )
            focus = flag.pop("applicationFocus")
            catalog = flag.pop("attributeCatalog")
            save(label + "-focus", focus)
            save(label + "-catalog", catalog)
            save(label + "-flag", flag)
            assert catalog["status"] == 0 and catalog["count"] > 0 and catalog["listsRole"]
            if flag["state"] == "empty":
                # Covered WebKit can omit both values. This is only a negative
                # control. A missing flag never establishes safe input.
                assert flag["status"] == -25212 and not catalog["listsProtection"]
                assert focus == {"status": -25212, "sameEditor": False}
            else:
                assert flag["state"] in ("unsupported", "unprotected")
            record = session.action(
                caller,
                label,
                shot,
                "desktop_keyboard",
                "press_key",
                strict=True,
                mcp={"operation": "press_key", "key": "cmd+a"},
                js={"key": "cmd+a"},
                expected=REFUSAL,
            )
            check_web_caret()
            assert not [e for e in editor_effects() if e["time"] >= record["start"]]
            report.record(label, "REFUSED, WEB CARET UNCHANGED")
        assert not any(result.startswith("FAIL") for result in report.results.values())


def editor_protection(pid: int) -> Payload:
    return json.loads(
        subprocess.check_output([BUILD / "Shortcuts", "protection", str(pid)], timeout=4)
    )


def protected_editor(session: Session, caller: str, key: str, mode: str, label: str) -> None:
    configure("reset")
    foreground = mode == "foreground"
    if foreground:
        bring_forward("Shortcuts", session.pid)
    else:
        bring_forward("Shield", session.shield)
    time.sleep(0.35)
    shot = session.observe(caller, label)
    initial = editor_protection(session.pid)
    assert initial["state"] in ("unsupported", "unprotected"), initial
    configure("protect-on-read" if foreground else mode)
    before = editor_protection(session.pid)
    assert before["state"] == ("protected" if mode == "protect" else initial["state"]), before
    try:
        record = session.action(
            caller,
            label,
            shot,
            "desktop_keyboard",
            "press_key",
            strict=not foreground,
            mcp={"operation": "press_key", "key": key},
            js={"key": key},
            expected="ActionUnsupportedForEnvironment" if foreground else REFUSAL,
        )
    finally:
        configure("protection-state")
        status = json.loads((CONTROL / "protection-state.json").read_bytes())
        after = editor_protection(session.pid)
        save(
            label + "-guard",
            {"initial": initial, "before": before, "after": after, "editor": status},
        )
    assert record["result"]["message"] == (
        "Cannot verify that the macOS editor is unprotected. No input sent."
    )
    assert after["state"] == "protected"
    assert status == {
        "protected": True,
        "focused": True,
        "unchanged": True,
        "lineReads": 0 if mode == "protect" else 2,
    }
    assert not [e for e in editor_effects() if e["time"] >= record["start"]]
    if foreground:
        first, last = record["before"], record["after"]
        assert first["front"] == last["front"] == session.pid and not record["events"]
        assert first["pointer"] == last["pointer"]
        for window in (session.target, session.sibling, session.cover):
            assert window_state(first, window) == window_state(last, window)
        order = record["ticks"][0]["order"]
        assert order[0] == session.target and {session.sibling, session.cover} <= set(order)
        for tick in record["ticks"]:
            assert tick["front"] == session.pid and not tick["active"] and tick["key"] == -1
            assert tick["buttons"] == tick["modifiers"] == 0
            assert tick["pointer"] == first["pointer"] and tick["order"] == order


def ctrl_redirect(session: Session, caller: str) -> None:
    configure("reset")
    bring_forward("Shield", session.shield)
    time.sleep(0.35)
    label = f"{caller}-ctrl-getter"
    shot = session.observe(caller, label)
    configure("ctrl-getter")
    record = session.action(
        caller,
        label,
        shot,
        "desktop_keyboard",
        "press_key",
        strict=True,
        mcp={"operation": "press_key", "key": "ctrl+a"},
        js={"key": "ctrl+a"},
        expected="SnapshotStale",
    )
    callbacks = [e for e in editor_effects() if e["time"] >= record["start"]]
    assert [e.get("lineRead") for e in callbacks] == [1, 2], "expected two reads and no command"


def check_web_caret() -> None:
    marker = CONTROL / "web-unchanged"
    marker.unlink(missing_ok=True)

    def ready() -> bool:
        if marker.is_file():
            return True
        configure("web-check")
        return marker.is_file()

    wait_for(ready, "unchanged WebKit caret")


def check_callback(session: Session, record: Payload, event: Payload) -> None:
    order = record["ticks"][0]["order"]
    assert [i for i in event["order"] if i in order] == order
    assert event["shieldKey"] and event["front"] == session.shield
    assert (
        event["buttons"] == event["modifiers"] == 0
        and event["pointer"] == record["before"]["pointer"]
    )
