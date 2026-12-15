"""Independent AppKit input ledger for the opted-in controller in Sky Box."""

from __future__ import annotations

import hashlib
import json
import math
import subprocess
import time
from typing import Any

from .probes import BUILD, EVIDENCE, bring_forward, fixture, probe, sample, wait_for


def verify(rows: list[dict[str, Any]]) -> None:
    pairs = [("key", "keyup"), ("down", "up"), ("shift", "unshift")]
    expected = [pairs[0], pairs[0]] + [pairs[i % 3] for i in range(60)]
    actual = [r["event"] for r in rows]
    assert actual == [kind for pair in expected for kind in pair], actual
    assert [r["length"] for r in rows if r["event"] == "key"] == list(range(1, 23))
    assert [r["count"] for r in rows if r["event"] == "up"] == list(range(1, 21))


def ledger() -> list[dict[str, Any]]:
    rows = (EVIDENCE / "Takeover.log").read_text().splitlines()
    return [json.loads(row) for row in rows if row.startswith("{") and '"event"' in row]


def capture(name: str, window: int) -> None:
    path = EVIDENCE / f"{name}.png"
    subprocess.run(["screencapture", "-x", "-l", str(window), path], check=True, timeout=5)
    assert path.stat().st_size


def stable_target(pid: int, x: float, y: float) -> None:
    # A single front sample missed late guest activation after capture.
    # Do not reactivate the target or interact with whatever displaced it.
    until = time.monotonic() + 5
    while True:
        state = sample(x, y)
        assert state["front"] == pid and state["hit"] == pid, "focus lost before arming"
        assert state["buttons"] == state["modifiers"] == 0
        if time.monotonic() >= until:
            return
        time.sleep(0.25)


def run_takeover() -> None:
    # Let the fresh guest finish login before launching the synthetic app.
    time.sleep(10)
    with fixture("Takeover") as pid:
        bring_forward("Takeover", pid)
        before = sample()
        assert before["front"] == pid
        window = next(w for w in before["windows"] if w["pid"] == pid and w["layer"] == 0)
        bounds = window["bounds"]
        x = bounds["X"] + bounds["Width"] / 2
        y = bounds["Y"] + bounds["Height"] / 3
        assert sample(x, y)["hit"] == pid
        assert before["buttons"] == before["modifiers"] == 0
        target = json.dumps({"pid": pid, "x": x, "y": y})
        capture("before", window["id"])
        try:
            stable_target(pid, x, y)
            output = probe("takeover", TAKEOVER_TARGET=target)
        except (AssertionError, subprocess.CalledProcessError):
            state = sample()
            owners = {w["owner"] for w in state["windows"] if w["pid"] == state["front"]}
            system = {"SecurityAgent", "System Settings", "loginwindow", "CoreServicesUIAgent"}
            print("fixture front", state["front"] == pid, "system UI front", bool(owners & system))
            raise
        wait_for(lambda: len(ledger()) >= 124, "missing AppKit transitions")
        time.sleep(0.25)
        rows = ledger()
        verify(rows)
        capture("after", window["id"])
        after = sample()
        assert after["front"] == pid
        assert after["buttons"] == after["modifiers"] == 0
        for fault in [[*rows, rows[1]], rows + rows[:2], rows[:-1]]:
            try:
                verify(fault)
            except AssertionError:
                continue
            raise AssertionError("ledger accepted duplicate release, late text, or missing up")
        trials = [json.loads(s[9:]) for s in output.splitlines() if s.startswith("takeover ")]
        assert [t["trial"] for t in trials] == list(range(60))
        result: dict[str, Any] = {
            "monitoring": "armed",
            "build": subprocess.check_output(["sw_vers", "-buildVersion"], text=True).strip(),
            "archive": hashlib.sha256((BUILD / "probes.tar.zst").read_bytes()).hexdigest(),
            "bounds": bounds,
            "events": len(rows),
            "trials": trials,
        }
        for synthetic in (False, True):
            group = [t for t in trials if t["synthetic"] == synthetic]
            assert len(group) == 30
            for t in group:
                assert t["detect"] <= t["hold"] <= min(t["host"], t["release"])
                t["hold_after_detection"] = t["hold"] - t["detect"]
            metrics: dict[str, list[int]] = {}
            for stage in ("detect", "hold", "hold_after_detection", "release", "host"):
                ns = sorted(t[stage] for t in group)
                metrics[stage] = [ns[math.ceil(q * len(ns)) - 1] for q in (0.50, 0.95)]
            label = "synthetic_tap" if synthetic else "direct"
            result[label] = metrics
            print(label, "p50/p95 ns", metrics)
        (EVIDENCE / "takeover.json").write_text(json.dumps(result, indent=2))
