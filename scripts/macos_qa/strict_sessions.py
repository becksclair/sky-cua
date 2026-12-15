"""One installed action with independent continuous observation of the foreground."""

from __future__ import annotations

import json
import os
import subprocess
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from live_desktop_smoke import appshot_action_fences
from macos_qa import cancellation, presence
from macos_qa.app_launch import INSTALL, LAUNCHER, RUNTIME, service_pid
from macos_qa.delivery import Desktop, Payload, coordinates, save, window_state
from macos_qa.gestures import verify_sampling
from macos_qa.overlay import lines
from macos_qa.packaging import Cell, executable, installed_repl
from macos_qa.probes import CONTROL, EVIDENCE, sample, wait_for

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
    verify_web_events: bool = False
    strip_command: str = "strip"

    def observe(self, caller: str, label: str) -> Payload:
        if caller == "mcp":
            return self.desktop.observe(self.target)
        return self.cell(
            label,
            f"""shot=await sky.get_app_state({{target:{{pid:{self.pid},window_id:'{self.target}'}},request_id:'check'}});
            show({{bounds:shot.appshot.bounds,elements:shot.appshot.semantic_projection.elements
                .filter(e=>['Inner list','Page row 001','Two columns','Clipped list','Partial row','Stacked lists','Nested rows','Increment fixture','Page check','Inner check','Gesture track'].includes(e.name)),
                  size:shot.image.dimensions}})""",
        )

    def point(
        self, caller: str, shot: Payload, node: Payload, *, offset: tuple[float, float] = (0.5, 0.5)
    ) -> tuple[tuple[float, float], dict[str, float]]:
        if caller == "mcp":
            return self.desktop.point(shot, node, offset=offset)
        size = shot["size"]
        return coordinates(
            shot["bounds"], node["bounds"], size["width"], size["height"], offset=offset
        )

    def shield_command(self, mode: str) -> None:
        command = CONTROL / "Shield"
        pending = command.with_suffix(".tmp")
        pending.write_text(mode)
        pending.replace(command)
        wait_for(lambda: not command.exists(), "set cover width")
        time.sleep(0.35)

    def measure(
        self,
        label: str,
        dispatch: Callable[[], Payload],
        *,
        strict: bool,
        point: tuple[float, ...] = (),
        require_cover: bool = False,
    ) -> Payload:
        peer = service_pid()
        self.desktop.call("session_presence", operation="release")
        presence.record(label + "-before", peer, [])
        before = sample(*point)
        if require_cover:
            latest = next(t for t in reversed(lines(EVIDENCE / "Shield.log")) if "order" in t)
            assert latest["active"] and latest["key"] == self.cover
            assert latest["buttons"] == latest["modifiers"] == 0
            assert latest["order"][0] == self.cover
        if strict or require_cover:
            assert before["front"] == self.shield, "cover is not active"
            if point:
                assert before["hit"] == self.shield, "covered point failed hit test"
        start = time.time()
        failure: AssertionError | RuntimeError | None = None
        try:
            result = dispatch()
        except (AssertionError, RuntimeError) as error:
            failure = error
            result = {"failed": repr(error)}
            # A second failure during readback must not erase the dispatch error.
            save(label + "-failure", {"before": before, "start": start, "result": result})
        returned = time.time()
        time.sleep(2.2)
        after = sample(*point)
        presence.record(label, peer, [] if strict else [presence.DISPLAY, presence.SYSTEM])
        covered_read = None
        published = after
        if self.verify_web_events and after["front"] == self.shield:
            # Keep the original cover in place through settlement and AX readback.
            # Only change the fixture bounds, never repeat a scroll.
            covered_read = self.desktop.observe(self.target)
            self.desktop.call("session_presence", operation="release")
            self.shield_command(self.strip_command)
            time.sleep(2.2)
            published = sample(*point)
            self.shield_command("full")
        trace = lines(EVIDENCE / "Shield.log")
        baseline = next(row for row in reversed(trace) if "order" in row and row["time"] <= start)
        ticks = [baseline, *(row for row in trace if "order" in row and row["time"] > start)]
        events = [row for row in trace if "order" not in row and row["time"] >= start]
        record = {
            "before": before,
            "after": after,
            "published": published,
            "readback": covered_read,
            "ticks": ticks,
            "events": events,
            "start": start,
            "returned": returned,
            "result": result,
        }
        save(label, record)
        verify_sampling(ticks, baseline["time"], returned)
        assert ticks[-1]["time"] >= returned + 2
        assert before["buttons"] == after["buttons"] == 0
        if strict or require_cover:
            assert not events
            assert baseline["order"][0] == self.cover and {self.target, self.sibling} <= set(
                baseline["order"]
            )
            for tick in ticks:
                assert tick["key"] == self.cover and tick["active"] and tick["front"] == self.shield
                assert tick["buttons"] == tick["modifiers"] == 0
                assert tick["pointer"] == before["pointer"] and tick["order"] == baseline["order"]
            assert after["front"] == self.shield and after["pointer"] == before["pointer"]
            assert window_state(before, self.sibling) == window_state(published, self.sibling)
            for window in (self.sibling, self.cover):
                assert window_state(before, window) == window_state(after, window)
        if failure is not None:
            raise failure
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
        require_cover: bool = False,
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
                    # Even a missing marker must leave the shared transport in sync.
                    try:
                        wait_for(interrupt.is_file, "callback before cancellation")
                    finally:
                        cancellation.interrupt(client, "cancel")
                        reply = cancellation.response(client)
                    return reply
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

        record = self.measure(label, send, strict=strict, point=point, require_cover=require_cover)
        if interrupt:
            assert interrupt.is_file(), "missing cancellation marker"
        result = record["result"]
        if expected:
            assert result["code"] == expected and result["message"]
            if caller == "js":
                assert result["retry"] == "never"
        else:
            assert result.get("success"), result
        return record


class ReplDisconnected(Exception):
    """The test closed its disposable client during an installed call."""


def process_gone(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


@contextmanager
def disposable_repl(env: dict[str, str], label: str) -> Iterator[tuple[Cell, Callable[[], None]]]:
    """Kill only the owned launcher and require its installed kernel to exit too."""
    hosts: list[subprocess.Popen[str]] = []
    node = INSTALL / "bin/node"
    stopped = False
    try:
        with installed_repl(
            LAUNCHER.parent / "node_repl", node, RUNTIME, env, on_start=hosts.append
        ) as cell:
            (host,) = hosts

            def stop() -> None:
                nonlocal stopped
                (kernel,) = map(
                    int,
                    subprocess.check_output(["pgrep", "-P", str(host.pid)], text=True).splitlines(),
                )
                assert executable(kernel) == executable(host.pid) == node.resolve()
                host.kill()
                assert host.wait(timeout=5) == -9
                wait_for(lambda: process_gone(kernel), "installed JavaScript kernel exit")
                stopped = True
                save(
                    f"repl-exit-{host.pid}",
                    {
                        "trial": label,
                        "exitedAt": time.time(),
                        "host": host.pid,
                        "kernel": kernel,
                        "executable": str(node.resolve()),
                        "hostExited": True,
                        "kernelExited": True,
                    },
                )
                raise ReplDisconnected

            yield cell, stop
            if stopped:
                # The killed process cannot complete installed_repl's normal shutdown.
                raise ReplDisconnected
    except ReplDisconnected:
        if not stopped:
            raise
