"""Callbacks from an inactive AppKit editor must stop before any redirected suffix."""

import json
import time
from dataclasses import replace
from functools import partial
from pathlib import Path

from macos_qa import cancellation
from macos_qa.delivery import Desktop, Payload, save
from macos_qa.packaging import Cell
from macos_qa.probes import CONTROL, Results, bring_forward, fixture, wait_for
from macos_qa.shortcuts import configure, editor_effects
from macos_qa.strict_editor import check_callback, editor_protection
from macos_qa.strict_sessions import REFUSAL, ReplDisconnected, Session, disposable_repl


def typing(desktop: Desktop, cell: Cell, report: Results) -> None:
    with fixture("Shortcuts") as pid, fixture("Shield", str(pid), binary="Background") as shield:
        session = Session(
            desktop,
            cell,
            desktop.window(pid, "Editor "),
            desktop.window(pid, "Peer "),
            desktop.window(shield, "Shield"),
            pid,
            shield,
        )
        (CONTROL / "shield-pid").write_text(str(shield))
        desktop.observe(session.target)
        desktop.call("session_presence", operation="release")
        time.sleep(5)
        for caller in ("mcp", "js"):
            for key in (False, True):
                for mode in (
                    "foreground",
                    "ordinary",
                    "strict",
                    "focus",
                    "late",
                    "protected",
                    "explicit",
                    "cancel",
                    "kill",
                    "nonkey",
                    "fallback",
                ):
                    report.check(
                        f"{caller}-{key}-{mode}",
                        partial(insert, session, report, caller, key, mode),
                    )
                if not key:
                    for mode in (
                        "redirect",
                        "protect-prefix",
                        "peer",
                        "unsupported",
                        "wrap",
                        "selected",
                        "suffix",
                        "late-peer",
                        "late-selection",
                    ):
                        report.check(
                            f"{caller}-{key}-{mode}",
                            partial(insert, session, report, caller, key, mode),
                        )
                    if caller == "mcp":
                        report.check(
                            "mcp-reader", partial(insert, session, report, caller, key, "reader")
                        )
        assert not any(v.startswith("FAIL") for v in report.results.values())


def insert(session: Session, report: Results, caller: str, key: bool, mode: str) -> None:
    strict = mode not in ("ordinary", "foreground", "fallback")
    configure("editor-key")
    configure("reset")
    if mode == "foreground":
        bring_forward("Shortcuts", session.pid)
    else:
        bring_forward("Shield", session.shield)
    time.sleep(0.35)
    if mode in ("nonkey", "fallback"):
        session = replace(session, target=session.sibling, sibling=session.target)
    if mode in ("protected", "selected"):
        configure(mode)
    marker = CONTROL / "insert-started"
    marker.unlink(missing_ok=True)
    control = CONTROL / "insert-mode"
    lost = mode in ("kill", "reader")
    control.write_text("delay" if mode == "cancel" or lost else mode)
    action = "press_key" if key else "type_text"
    label = f"{caller}-{action}-{mode}"
    prefix = "x" if key else "a" * 18 + "🌙"
    text = prefix + ("" if key else "tail")
    if mode == "wrap":
        text = prefix + "w" * 60
    if mode == "unsupported":
        text += "\t"
    args = {"key": "x"} if key else {"text": text}
    # These count what the action itself reads. The look that follows it reads too.
    measured = {"include_observation": False} if mode in ("strict", "protect-prefix") else {}
    late = mode in ("late", "late-peer", "late-selection")
    expected = None
    if mode in ("protected", "explicit", "unsupported", "nonkey"):
        expected = REFUSAL
    elif mode == "focus" or late:
        expected = "SnapshotStale"
    elif mode in ("redirect", "peer", "cancel", "suffix", "protect-prefix"):
        expected = (
            "CuaActionOutcomeUnknown" if caller == "mcp" else "SKY_CUA_ACTION_OUTCOME_UNKNOWN"
        )
    armed_after = time.time()
    try:
        if lost:
            record = lose_client(session, caller, mode, marker, action, args, label)
        else:
            shot = session.observe(caller, label)
            if mode == "strict":
                configure("count-reads")
            if mode in ("focus", "explicit"):
                configure(mode)
            if mode in ("explicit", "protect-prefix"):
                before = editor_protection(session.pid)
                if mode == "explicit":
                    assert before["state"] == "protected"
                else:
                    assert before["state"] in ("unsupported", "unprotected")
                save(label + "-guard-before", before)
            if late or mode == "suffix":
                (CONTROL / "read-redirect").unlink(missing_ok=True)
                configure(mode)
            record = session.action(
                caller,
                label,
                shot,
                "desktop_keyboard",
                action,
                strict=strict,
                mcp={"operation": action, **args, **measured},
                js=args,
                expected=expected,
                interrupt=marker if mode == "cancel" else None,
            )
    finally:
        control.unlink()
    callbacks = [e for e in editor_effects() if e["time"] >= record["start"]]
    if mode in ("explicit", "protect-prefix"):
        configure("protection-state")
        state = json.loads((CONTROL / "protection-state.json").read_bytes())
        assert state["protected"] and state["focused"]
        after = editor_protection(session.pid)
        save(label + "-guard-after", after)
        assert after["state"] == "protected"
        # A refusal is appropriate only before the first possible insertion.
        protection_reason = "editor is unprotected" in record["result"]["message"]
        assert protection_reason == (mode == "explicit")
        trial = [e for e in editor_effects() if e["time"] >= armed_after]
        (activation,) = [e for e in trial if "protect" in e]
        assert (activation["time"] < record["start"]) == (mode == "explicit")
        assert not any(e.get("protectedRead") for e in trial)
    reads = [e["valueRead"] for e in callbacks if "valueRead" in e]
    if mode == "strict":
        assert reads == ([1, 2, 3] if key else [1, 2, 3, 4, 5]), "unexpected clean getter count"
    if late or mode == "suffix":
        assert reads == ([1, 2, 3, 4] if mode == "suffix" else [1, 2])
    pairs = [e for e in callbacks if "pair" in e]
    effects = [e for e in callbacks if "action" in e]
    if strict:
        assert all(e["window"] == session.target for e in pairs)
        assert [e["pair"] for e in pairs] == ["down", "up"] * len(effects)

    if mode in ("peer", "late-peer"):
        changed = CONTROL / "peer-key"
        changed.unlink(missing_ok=True)
        session.shield_command("peer-check")
        assert changed.is_file(), "peer never took over the key window"
    if late or mode == "suffix":
        assert (CONTROL / "read-redirect").read_text() == ("4" if mode == "suffix" else "2")
    if late or mode in ("focus", "protected", "explicit", "unsupported", "nonkey"):
        assert not effects
        report.record(label, "REFUSED, NO INSERTION")
        return
    partial = lost or mode in ("redirect", "peer", "cancel", "suffix", "protect-prefix")
    assert len(effects) == (1 if key or partial else 4 if mode == "wrap" else 2)
    if mode == "fallback":
        assert record["result"]["diagnostics"][0]["code"] == "ProcessTargetedInputUnavailable"
        assert (
            record["before"]["front"] == session.shield and record["after"]["front"] == session.pid
        )
    elif mode == "selected":
        assert effects[-1]["text"] == text
    else:
        assert effects[-1]["text"] == "sky🌙" + (prefix if partial else text) + "text"
    for event in effects:
        assert event["window"] == session.target and event["action"] == "insert"
        assert event["editor"] == ("Peer" if mode == "fallback" else "Editor")
        if strict:
            check_callback(session, record, event)
    report.record(label, "ONE PAIR, NO REPLAY" if partial else "TARGET ONLY")


def lose_client(
    session: Session,
    caller: str,
    mode: str,
    marker: Path,
    action: str,
    args: dict[str, str],
    label: str,
) -> Payload:
    # Observe before measure releases the observation's presence hold.
    if caller == "mcp":
        shot = session.desktop.observe(session.target)
        with cancellation.subject(session.desktop, mode) as victim:

            def submit() -> Payload:
                cancellation.submit(
                    victim, shot, "desktop_keyboard", operation=action, background_only=True, **args
                )
                wait_for(marker.is_file, "first editor callback")
                cancellation.interrupt(victim, mode)
                if mode == "reader":
                    time.sleep(1)
                return {}

            return session.measure(label, submit, strict=True)

    with disposable_repl(session.desktop.env, label) as (cell, stop):
        cell(
            "Initialize typing client",
            """const {sky}=await import('@heliasar/sky-cua'); const show=v=>nodeRepl.write(JSON.stringify(v));let shot;show(true)""",
        )
        replace(session, cell=cell).observe(caller, "Before disconnect")
        fields = json.dumps({"background_only": True, **args})

        def disconnect(_: str) -> None:
            wait_for(marker.is_file, "first JavaScript editor callback")
            stop()

        def submit_js() -> Payload:
            try:
                cell(
                    "Disconnect during insertion",
                    f"show(await sky.{action}({{observation:shot.observation,...{fields}}}))",
                    cancel_when=disconnect,
                )
            except ReplDisconnected:
                return {"kernelExited": True}
            raise AssertionError("JavaScript client did not disconnect")

        return session.measure(label, submit_js, strict=True)
