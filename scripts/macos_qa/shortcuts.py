"""Count actual editor and Electron effects, including late arrivals after timeout."""

import json
import time
from typing import Any

from live_desktop_smoke import appshot_action_fences
from macos_qa.delivery import Desktop, daemon, engine_app, save, verify_trace, window_state
from macos_qa.probes import CONTROL, EVIDENCE, bring_forward, fixture, sample, wait_for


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
) -> None:
    bring_forward("Cover", cover, "full")
    shot = d.observe(window)
    d.point(shot, next(e for e in shot["elements"] if e.get("bounds") and e["bounds"]["width"] > 0))
    if label in ("focus", "rename", "sheet", "disabled-late", "selection", "read-timeout"):
        configure({"disabled-late": "disable", "selection": "selected"}.get(label, label))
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
    start = time.time()
    try:
        result = d.call(
            "desktop_keyboard",
            operation="press_key",
            key=key,
            expected_error=error,
            **appshot_action_fences(shot),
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
            assert (effect["time"] > returned) == (label == "timeout")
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
    if not error:
        codes = {item["code"] for item in result["diagnostics"]}
        assert ("ProcessTargetedInputUnavailable" in codes) == foreground, result
        if not foreground:
            assert "ShortcutEffectVerified" in codes, result


def run_shortcuts() -> None:
    with daemon() as d:
        check_shortcuts(d)


def check_shortcuts(d: Desktop) -> None:
    with fixture("Shortcuts") as pid, fixture("Cover", "partial", str(pid)) as cover:
        window = d.window(pid, "Editor ")
        peer = d.window(pid, "Peer ")
        bring_forward("Cover", cover, "full")
        configure("redirect")
        exercise(
            d,
            pid,
            cover,
            window,
            peer,
            "ctrl+a",
            "redirect",
            error="SnapshotStale",
            foreground=True,
        )
        assert [
            json.loads(line) for line in (EVIDENCE / "Shortcuts.log").read_text().splitlines()
        ] == [{"redirected": True}]
    (EVIDENCE / "Shortcuts.log").rename(EVIDENCE / "redirect.log")

    with fixture("Shortcuts") as pid:
        # Keep a foreground reference for the behavior of this responder.
        bring_forward("Shortcuts", pid)
        for key, title in (
            ("cmd+a", "Editor 1 0:9"),
            ("ctrl+a", "Editor 2 0:0"),
            ("cmd+a", "Editor 3 0:9"),
        ):
            configure("reset")
            if title == "Editor 3 0:9":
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
        print("Foreground editor reference passed", flush=True)
    (EVIDENCE / "Shortcuts.log").rename(EVIDENCE / "foreground.log")

    with fixture("Shortcuts") as pid, fixture("Cover", "partial", str(pid)) as cover:
        window = d.window(pid, "Editor ")
        peer = d.window(pid, "Peer ")
        for key, label, title, error in (
            ("cmd+a", "select", "Editor 1 0:9", None),
            ("ctrl+a", "caret", "Editor 2 0:0", None),
            ("cmd+a", "selected", None, None),
            ("cmd+a", "disable", None, "ActionUnsupportedForEnvironment"),
            ("cmd+a", "duplicate", None, "ActionUnsupportedForEnvironment"),
            ("ctrl+a", "custom", None, "ActionUnsupportedForEnvironment"),
            ("cmd+a", "rename", None, "SnapshotStale"),
            ("ctrl+a", "focus", None, "SnapshotStale"),
            ("cmd+a", "selection", None, "SnapshotStale"),
            ("cmd+a", "disabled-late", None, "SnapshotStale"),
            ("ctrl+a", "read-timeout", None, "DesktopRequestDeadlineExceeded"),
            ("cmd+a", "timeout", "Editor 3 0:9", "CuaActionOutcomeUnknown"),
            ("cmd+a", "sheet", None, "SnapshotStale"),
        ):
            configure("reset")
            if label in ("disable", "duplicate", "custom", "selected"):
                configure(label)
            if label == "timeout":
                (CONTROL / "delay").touch()
            exercise(d, pid, cover, window, peer, key, label, title, error)
            if label == "timeout":
                (CONTROL / "delay").unlink()
        effects = [
            json.loads(line) for line in (EVIDENCE / "Shortcuts.log").read_text().splitlines()
        ]
        assert [(e["editor"], e["count"], e["action"]) for e in effects] == [
            ("Editor", 1, "select"),
            ("Editor", 2, "moveToBeginningOfParagraph:"),
            ("Editor", 3, "select"),
        ]
    with engine_app("electron") as pid, fixture("Cover", "partial", str(pid)) as cover:
        window = d.window(pid, "SkySibling ")
        peer = d.window(pid, "SkyTarget ")
        for n, key in enumerate(["cmd+j", "ctrl+j"], 1):
            exercise(
                d,
                pid,
                cover,
                window,
                peer,
                key,
                "electron-" + key,
                f"SkySibling {key} {n}",
                foreground=True,
            )
