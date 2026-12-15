"""One installed action with independent continuous observation of the foreground."""

from __future__ import annotations

import json
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from live_desktop_smoke import appshot_action_fences
from macos_qa import cancellation, presence
from macos_qa.app_launch import service_pid
from macos_qa.delivery import Desktop, Payload, save, window_state
from macos_qa.gestures import verify_sampling
from macos_qa.overlay import lines
from macos_qa.packaging import Cell
from macos_qa.probes import EVIDENCE, sample, wait_for

REFUSAL = "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE"


@dataclass
class Session:
    desktop: Desktop
    cell: Cell
    target: int
    sibling: int
    cover: int
    pid: int
    shield: int

    def observe(self, caller: str, label: str) -> Payload:
        if caller == "mcp":
            return self.desktop.observe(self.target)
        return self.cell(
            label,
            f"""shot=await sky.get_app_state({{target:{{pid:{self.pid},window_id:'{self.target}'}},request_id:'check'}});
            show({{bounds:shot.appshot.bounds}})""",
        )

    def measure(
        self,
        label: str,
        dispatch: Callable[[], Payload],
        *,
        strict: bool,
        point: tuple[float, ...] = (),
    ) -> Payload:
        peer = service_pid()
        self.desktop.call("session_presence", operation="release")
        presence.record(label + "-before", peer, [])
        before = sample(*point)
        if strict:
            assert before["front"] == self.shield
            if point:
                assert before["hit"] == self.shield
        start = time.time()
        result = dispatch()
        returned = time.time()
        time.sleep(2.2)
        after = sample(*point)
        trace = lines(EVIDENCE / "Shield.log")
        baseline = next(row for row in reversed(trace) if "order" in row and row["time"] <= start)
        ticks = [baseline, *(row for row in trace if "order" in row and row["time"] > start)]
        events = [row for row in trace if "order" not in row and row["time"] >= start]
        record = {
            "before": before,
            "after": after,
            "ticks": ticks,
            "events": events,
            "start": start,
            "returned": returned,
            "result": result,
        }
        save(label, record)
        verify_sampling(ticks, baseline["time"], returned)
        assert ticks[-1]["time"] >= returned + 2
        presence.record(label, peer, [] if strict else [presence.DISPLAY, presence.SYSTEM])
        assert before["buttons"] == after["buttons"] == 0
        if strict:
            assert not events
            assert baseline["order"][0] == self.cover and {self.target, self.sibling} <= set(
                baseline["order"]
            )
            for tick in ticks:
                assert tick["key"] == self.cover and tick["active"] and tick["front"] == self.shield
                assert tick["buttons"] == tick["modifiers"] == 0
                assert tick["pointer"] == before["pointer"] and tick["order"] == baseline["order"]
            assert after["front"] == self.shield and after["pointer"] == before["pointer"]
            for window in (self.sibling, self.cover):
                assert window_state(before, window) == window_state(after, window)
        return record

    def action(
        self,
        caller: str,
        label: str,
        shot: Payload,
        tool: str,
        method: str,
        *,
        strict: bool,
        mcp: Payload,
        js: Payload,
        point: tuple[float, ...] = (),
        expected: str | None = None,
        interrupt: Path | None = None,
    ) -> Payload:
        policy = {"background_only": True} if strict else {}

        def send() -> Payload:
            if interrupt:
                interrupt.unlink(missing_ok=True)
            if caller == "mcp":
                if interrupt:
                    client = self.desktop.client
                    cancellation.submit(client, shot, tool, **mcp, **policy)
                    wait_for(interrupt.is_file, "callback before cancellation")
                    cancellation.interrupt(client, "cancel")
                    return cancellation.response(client)
                return self.desktop.call(
                    tool, expected_error=expected, **appshot_action_fences(shot), **mcp, **policy
                )
            args = json.dumps({**js, **policy})
            signal = ", {signal: controller.signal}" if interrupt else ""
            call = f"""show(await sky.{method}({{observation:shot.observation,...{args}}}{signal})
                .catch(e=>({{code:e.code,message:e.message,retry:e.retry}})))"""
            if interrupt:
                call = f"""{{
                    const fs = await import('node:fs');
                    const controller = new AbortController();
                    const timer = setInterval(() => {{
                        if (fs.existsSync({json.dumps(str(interrupt))})) controller.abort();
                    }}, 4);
                    try {{ {call} }} finally {{ clearInterval(timer); }}
                }}"""
            return self.cell(label, call)

        record = self.measure(label, send, strict=strict, point=point)
        result = record["result"]
        if expected:
            assert result["code"] == expected and result["message"]
            if caller == "js":
                assert result["retry"] == "never"
        else:
            assert result.get("success"), result
        return record
