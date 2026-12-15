"""Observe editor callbacks independently of the installed action response."""

import time

from macos_qa.delivery import Desktop
from macos_qa.packaging import Cell
from macos_qa.probes import CONTROL, Results, bring_forward, fixture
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
                        order = record["ticks"][0]["order"]
                        assert [i for i in event["order"] if i in order] == order
                        assert event["shieldKey"]
                        assert event["buttons"] == event["modifiers"] == 0
                        if caller == "mcp":
                            assert any(
                                d["code"] == "ShortcutEffectVerified"
                                for d in record["result"]["diagnostics"]
                            )
                    report.record(label, "ONE VERIFIED SELECTION")
            for key in ("cmd+a", "cmd+down", "cmd+up"):
                configure("reset")
                label = f"{caller}-cancel-{key}"
                shot = session.observe(caller, label)
                delay = CONTROL / "delay"
                delay.touch()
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
                events = [e for e in editor_effects() if e["time"] >= record["start"]]
                assert len(events) == 1 and events[0]["shieldKey"] and events[0]["window"] == target
                assert events[0]["action"] == "select" and events[0]["editor"] == "Editor"
                report.record(label, "ONE SELECTION, NO REPLAY")
            for key, change, after in (
                ("cmd+a", "disable", False),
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
