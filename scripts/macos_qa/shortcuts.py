"""Count actual editor and Electron effects, including late arrivals after timeout."""

import json
import time
from contextlib import closing
from functools import partial
from typing import Any

from live_desktop_smoke import appshot_action_fences
from macos_qa.app_launch import (
    RUNTIME,
    SERVICE,
    environment,
    install,
    installed_client,
    restart_service,
    service_pid,
)
from macos_qa.cua import start_service
from macos_qa.delivery import Desktop, daemon, engine_app, save, verify_trace, window_state
from macos_qa.packaging import record_archive
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    bring_forward,
    fixture,
    process,
    sample,
    wait_for,
)


def configure(command: str) -> None:
    marker = CONTROL / "Shortcuts"
    pending = marker.with_suffix(".tmp")
    pending.write_text(command)
    pending.replace(marker)
    wait_for(lambda: not marker.exists(), command)


def exercise(
    d: Desktop,
    pid: int,
    cover: int,
    window: int,
    peer: int,
    key: str,
    label: str,
    title: str | None = None,
    error: str | None = None,
    foreground: bool = False,
    change: str | None = None,
    strict: bool = False,
) -> None:
    bring_forward("Cover", cover, "full")
    shot = d.observe(window)
    d.point(shot, next(e for e in shot["elements"] if e.get("bounds") and e["bounds"]["width"] > 0))
    if change:
        configure(change)
        time.sleep(0.35)
    before = sample()
    save(label + "-before", before)
    assert before["front"] == cover

    def stack(state: dict[str, Any]) -> list[int]:
        return [w["id"] for w in state["windows"] if w["pid"] in (cover, pid) and w["layer"] == 0]

    order = stack(before)
    assert window in order and peer in order and window_state(before, order[0])["pid"] == cover
    if label == "sheet":
        assert len(order) == 4, "Expected the attached sheet beside the three fixture windows"
    if label.endswith("blocked"):
        assert any(w["pid"] == pid and w["title"] == "Blocking dialog" for w in before["windows"])
    start = time.time()
    try:
        result = d.call(
            "desktop_keyboard",
            operation="press_key",
            key=key,
            expected_error=error,
            **appshot_action_fences(shot),
            **({"background_only": True} if strict else {}),
            # The late effect must land after the action's own reply, not after the look.
            **({"include_observation": False} if label.endswith("timeout") else {}),
        )
    finally:
        returned = time.time()
        time.sleep(2 if label.endswith("timeout") else 0.55)
        after = sample()
        save(label + "-after", after)
        log = (EVIDENCE / "Cover.log").read_text().splitlines()
        # Refusals can finish between two samples. Keep the bracketing
        # tick and watch the cover's activation notifications independently.
        ticks = [json.loads(line) for line in log if '"order"' in line]
        trace = ticks[max(i for i, t in enumerate(ticks) if t["time"] <= start) :]
        assert start - trace[0]["time"] < 0.1 and trace[-1]["time"] > returned + 0.45
        save(label + "-trace", {"start": start, "returned": returned, "samples": trace})
        assert not any('"key"' in line for line in log)
        assert before["pointer"] == after["pointer"]
        assert before["modifiers"] == after["modifiers"] == 0
        assert window_state(before, peer) == window_state(after, peer)
        assert [w for w in before["windows"] if w["pid"] == cover] == [
            w for w in after["windows"] if w["pid"] == cover
        ]
        expected = title or window_state(before, window)["title"]
        actual = window_state(after, window)["title"]
        print(label, actual, after["front"], flush=True)
        assert actual == expected, (expected, actual)
        if title and not foreground:
            effect = json.loads((EVIDENCE / "Shortcuts.log").read_text().splitlines()[-1])
            assert effect["time"] >= start
            assert (effect["time"] > returned) == label.endswith("timeout")
            assert effect["window"] == window and effect["front"] == cover
            assert effect["pointer"] == before["pointer"]
            assert [w for w in effect["order"] if w in order] == order
        if foreground:
            assert after["front"] == pid and stack(after)[0] == window
            assert all(tick["pointer"] == before["pointer"] for tick in trace)
            assert trace[0]["active"] and trace[0]["order"] == order
            assert all(tick["order"][0] != peer for tick in trace)
            assert all(
                not tick["active"] and tick["order"] == stack(after)
                for tick in trace
                if tick["time"] >= returned + 0.25
            )
        else:
            assert after["front"] == cover and order == stack(after)
            assert not any(
                '"resigned"' in line and json.loads(line)["time"] >= start for line in log
            )
            verify_trace(trace, order, before["pointer"], returned=returned, settling=returned)
    if strict and error:
        assert "verified selection route" in result["message"], result
    if not error:
        codes = {item["code"] for item in result["diagnostics"]}
        assert ("ProcessTargetedInputUnavailable" in codes) == foreground, result
        if not foreground:
            assert "ShortcutEffectVerified" in codes, result


def run_shortcuts() -> None:
    if not (BUILD / "sky-cua-darwin-arm64.tar.gz").exists():
        with daemon() as d:
            check_shortcuts(d)
        return

    record_archive()
    install()
    restart_service()
    env = environment()
    with process("daemon", [str(SERVICE), "daemon"], env=env, cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed service socket")
        assert start_service("cua") == peer
        with closing(installed_client(env)) as client:
            check_shortcuts(Desktop(client, env))
        assert service_pid() == peer


def editor_effects() -> list[dict[str, Any]]:
    return [json.loads(line) for line in (EVIDENCE / "Shortcuts.log").read_text().splitlines()]


def check_document_start(d: Desktop) -> None:
    """Compare Command+Up on multiline text with the foreground menu command."""
    with fixture("Shortcuts") as pid:
        bring_forward("Shortcuts", pid)
        window = d.window(pid, "Editor ")
        for n, case in enumerate(("multiline", "multiline-caret"), 1):
            configure("reset")
            configure(case)
            shot = d.observe(window)
            assert sample()["front"] == pid
            d.call(
                "desktop_keyboard",
                operation="press_key",
                key="cmd+up",
                **appshot_action_fences(shot),
            )
            title = f"Editor {n} 0:0"
            wait_for(lambda t=title: window_state(sample(), window)["title"] == t, title)
        reference = editor_effects()
        assert [e["action"] for e in reference] == ["start", "start"], reference
        assert all(e["front"] == pid and e["range"] == [0, 0] for e in reference), reference
        assert {e["text"] for e in reference} == {"one 🌙\ntwo\nthree"}
    (EVIDENCE / "Shortcuts.log").rename(EVIDENCE / "start-foreground.log")

    with fixture("Shortcuts") as pid, fixture("Cover", "partial", str(pid)) as cover:
        window = d.window(pid, "Editor ")
        peer = d.window(pid, "Peer ")
        check = partial(exercise, d, pid, cover, window, peer, "cmd+up")
        for n, case in enumerate(("multiline", "multiline-caret"), 1):
            configure("reset")
            configure(case)
            # A missing menu binding still cannot authorize a strict shortcut.
            configure("start-missing")
            effects = editor_effects()
            refusal = "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE"
            check(f"start-strict-{case}", error=refusal, strict=True)
            assert editor_effects() == effects
            configure("reset")
            configure(case)
            check("start-" + case, f"Editor {n} 0:0")
        assert [(e["range"], e["text"]) for e in editor_effects()] == [
            (e["range"], e["text"]) for e in reference
        ]

        for case in ("at-start", "start-disabled", "start-duplicate", "start-custom", "protected"):
            configure("reset")
            configure(case)
            check(case, error=None if case == "at-start" else "ActionUnsupportedForEnvironment")

        for change in ("start-modifier", "start-disabled", "selected", "focus", "protected"):
            configure("reset")
            error = "ActionUnsupportedForEnvironment" if change == "protected" else "SnapshotStale"
            check("start-late-" + change, error=error, change=change)

        configure("reset")
        (CONTROL / "delay").touch()
        check("start-timeout", "Editor 3 0:0", "CuaActionOutcomeUnknown")
        (CONTROL / "delay").unlink()

        # Without a menu equivalent, the responder handles the key in front.
        configure("reset")
        configure("start-missing")
        check("start-missing", "Editor 5 0:0", foreground=True)
        configure("reset")
        configure("modal")
        check("start-blocked", error="ActionRequiresPhysicalInput")
        assert [e["action"] for e in editor_effects()] == [
            "select",
            "select",
            "select",
            "responder-start",
            "moveToBeginningOfDocument:",
        ]
    (EVIDENCE / "Shortcuts.log").rename(EVIDENCE / "start-covered.log")


def check_shortcuts(d: Desktop) -> None:
    check_document_start(d)
    with fixture("Shortcuts") as pid, fixture("Cover", "partial", str(pid)) as cover:
        window = d.window(pid, "Editor ")
        peer = d.window(pid, "Peer ")
        # A nonempty selection requires foreground delivery. Mutate the
        # observed recipient during activation, before any key can be sent.
        changes = [
            ("ctrl+a", "redirect"),
            ("cmd+down", "redirect"),
            ("cmd+down", "reselect"),
            ("cmd+down", "rebind"),
            ("cmd+down", "deactivate-item"),
        ]
        for key, change in changes:
            bring_forward("Cover", cover, "full")
            configure("reset")
            configure(change)
            exercise(
                d,
                pid,
                cover,
                window,
                peer,
                key,
                key + "-" + change,
                error="SnapshotStale",
                foreground=True,
            )
        configure("modal")
        exercise(
            d, pid, cover, window, peer, "cmd+down", "blocked", error="ActionRequiresPhysicalInput"
        )
        assert [
            json.loads(line) for line in (EVIDENCE / "Shortcuts.log").read_text().splitlines()
        ] == [{"activated": change} for _, change in changes]
    (EVIDENCE / "Shortcuts.log").rename(EVIDENCE / "redirect.log")

    with fixture("Shortcuts") as pid:
        # Keep a foreground reference for the behavior of this responder.
        bring_forward("Shortcuts", pid)
        for key, title in (
            ("cmd+a", "Editor 1 0:9"),
            ("ctrl+a", "Editor 2 0:0"),
            ("cmd+down", "Editor 3 9:0"),
            ("cmd+a", "Editor 4 0:9"),
        ):
            configure("reset")
            if title == "Editor 4 0:9":
                configure("large")
            window = d.window(pid, "Editor ")
            shot = d.observe(window)
            assert sample()["front"] == pid
            result = d.call(
                "desktop_keyboard", operation="press_key", key=key, **appshot_action_fences(shot)
            )
            assert not any(
                item["code"] == "ShortcutEffectVerified" for item in result.get("diagnostics", [])
            )
            wait_for(lambda w=window, t=title: window_state(sample(), w)["title"] == t, title)
        reference = json.loads((EVIDENCE / "Shortcuts.log").read_text().splitlines()[2])
        assert reference["action"] == "end" and reference["front"] == pid, reference
        assert reference["range"] == [9, 0] and reference["text"] == "sky🌙text"
        print("Foreground editor reference passed", flush=True)
    (EVIDENCE / "Shortcuts.log").rename(EVIDENCE / "foreground.log")

    with fixture("Shortcuts") as pid, fixture("Cover", "partial", str(pid)) as cover:
        window = d.window(pid, "Editor ")
        peer = d.window(pid, "Peer ")
        check = partial(exercise, d, pid, cover, window, peer)
        for key, label, title in (
            ("cmd+a", "select", "Editor 1 0:9"),
            ("ctrl+a", "caret", "Editor 2 0:0"),
            ("cmd+down", "end", "Editor 3 9:0"),
        ):
            configure("reset")
            check(key, label, title)

        for key, label in (
            ("cmd+a", "selected"),
            ("cmd+down", "at-end"),
            ("cmd+a", "disable"),
            ("cmd+a", "duplicate"),
            ("ctrl+a", "custom"),
            ("cmd+down", "end-disabled"),
            ("cmd+down", "end-duplicate"),
            ("cmd+down", "end-custom"),
            ("cmd+down", "large"),
        ):
            configure("reset")
            configure(label)
            error = None if label in ("selected", "at-end") else "ActionUnsupportedForEnvironment"
            check(key, label, error=error)

        for key, change in (
            ("cmd+a", "rename"),
            ("ctrl+a", "focus"),
            ("cmd+a", "selected"),
            ("cmd+a", "disable"),
            ("cmd+down", "end-modifier"),
            ("cmd+down", "selected"),
            ("cmd+down", "focus"),
            ("cmd+down", "end-disabled"),
        ):
            configure("reset")
            check(key, key + "-late-" + change, error="SnapshotStale", change=change)

        configure("reset")
        check(
            "cmd+down",
            "read-timeout",
            error="DesktopRequestDeadlineExceeded",
            change="read-timeout",
        )
        (CONTROL / "delay").touch()
        check("cmd+down", "timeout", "Editor 4 9:0", "CuaActionOutcomeUnknown")
        (CONTROL / "delay").unlink()
        configure("reset")
        check("cmd+down", "sheet", error="SnapshotStale", change="sheet")
        # A fresh observation of the focused sheet permits ordinary foreground keys.
        bring_forward("Shortcuts", pid, "sheet-focus")
        shot = d.observe(window)
        assert any(e["role"] == "dialog" for e in shot["elements"])
        d.call(
            "desktop_keyboard", operation="press_key", key="cmd+down", **appshot_action_fences(shot)
        )
        events = EVIDENCE / "Shortcuts.log"
        wait_for(lambda: len(events.read_text().splitlines()) >= 5, "sheet command")
        effects = [json.loads(line) for line in events.read_text().splitlines()]
        assert [(e["editor"], e["count"], e["action"]) for e in effects] == [
            ("Editor", 1, "select"),
            ("Editor", 2, "moveToBeginningOfParagraph:"),
            ("Editor", 3, "select"),
            ("Editor", 4, "select"),
            ("Sheet", 1, "end"),
        ]
        assert effects[-1]["front"] == pid
        for effect in effects[2:]:
            assert effect["range"] == reference["range"] and effect["text"] == reference["text"]
    with engine_app("electron") as pid, fixture("Cover", "partial", str(pid)) as cover:
        window = d.window(pid, "SkySibling ")
        peer = d.window(pid, "SkyTarget ")
        for n, key in enumerate(["cmd+j", "ctrl+j", "cmd+down", "cmd+up"], 1):
            exercise(
                d,
                pid,
                cover,
                window,
                peer,
                key,
                "electron-" + key,
                f"SkySibling {key.replace('down', 'ArrowDown').replace('up', 'ArrowUp')} {n}",
                foreground=True,
            )
