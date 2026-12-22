"""Installed-client replay in the disposable Sky Box guest. No inference."""

import hashlib
import json
import os
import random
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Iterator
from contextlib import ExitStack, closing, contextmanager
from dataclasses import dataclass
from pathlib import Path
from tempfile import TemporaryDirectory

from effect_trace import Row, Trace, join_markers, now, report
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    SERVICE,
    environment,
    install,
    installed_client,
    restart_service,
)
from macos_qa.appshot import rpc
from macos_qa.delivery import Desktop, control
from macos_qa.packaging import Cell, executable, installed_repl, service_pid
from macos_qa.probes import CONTROL, EVIDENCE, bring_forward, fixture, process, sample, wait_for

WORDS = ["Cedar", "Maple", "Birch", "Willow"]
SEED = 162
TRACE = EVIDENCE / "effects.jsonl"


def ledger() -> Row:
    return json.loads((CONTROL / "ledger").read_bytes())


def command(value: str) -> Row:
    before = now()
    marker = CONTROL / "Effects"
    tmp = CONTROL / "next"
    tmp.write_text(value)
    tmp.replace(marker)
    wait_for(lambda: not marker.exists(), "AppKit command", 3)
    state = ledger()
    assert before <= state["clock"] <= now(), "guest clocks disagree"
    return state


@contextmanager
def stalled(endpoint: Path, trace: Trace) -> Iterator[None]:
    path = INSTALL / "bin/runtimes/darwin-arm64/sky-cua-overlay-host"
    pid = service_pid(endpoint.with_name("agent-cursor.sock"))
    assert pid > 1 and executable(pid) == path

    def resume() -> None:
        if executable(pid) == path:
            os.kill(pid, signal.SIGCONT)
            trace.mark("resume", step=1)

    timer = threading.Timer(1, resume)
    os.kill(pid, signal.SIGSTOP)
    try:
        wait_for(
            lambda: (
                subprocess.check_output(["ps", "-p", str(pid), "-o", "state="])
                .strip()
                .startswith(b"T")
            ),
            "renderer stopped",
            1,
        )
        trace.mark("stall")
        timer.start()
        yield
    finally:
        if timer.ident is None:
            resume()
        else:
            timer.join()


@dataclass
class Driver:
    desktop: Desktop
    cell: Cell | None
    endpoint: Path
    owner: int
    peer: int
    js_bytes: list[int]
    calls: int = 10000

    def ipc(self, trace: Trace, js: bool, before: int) -> None:
        size = self.js_bytes.pop() if js else self.desktop.client.payload_bytes - before
        trace.mark("ipc", bytes=size)

    def observe(self, js: bool, trace: Trace) -> Row:
        before = self.desktop.client.payload_bytes
        trace.mark("observe")
        if js:
            assert self.cell
            shot = self.cell(
                "Observe keypad",
                """
                shot=await sky.get_app_state({target,request_id:'observe'});
                show(shot.appshot.semantic_projection)
            """,
            )
        else:
            self.calls += 1
            reply = self.desktop.client.tools_call(
                self.calls,
                "observe",
                {"surface": "desktop", "window_id": str(self.owner), "element_limit": 1500},
            )
            assert not reply.get("isError")
            shot = grouped_structured_result(reply)
            assert int(shot["window_id"]) == self.owner
        trace.mark("observed")
        self.ipc(trace, js, before)
        return shot

    def click(self, js: bool, shot: Row, pixels: Row, trace: Trace) -> Row:
        before = self.desktop.client.payload_bytes
        self.calls += 1
        if js:
            assert self.cell
            code = (
                f"show(await sky.click({{observation:shot.observation,...{json.dumps(pixels)}}})"
                ".catch(e=>{if(!e.code) throw e; return {success:false,code:e.code}}))"
            )
            trace.mark("submit")
            result = self.cell("Press observed control", code)
        else:
            args = {"operation": "click", **appshot_action_fences(shot), **pixels}
            trace.mark("submit")
            reply = self.desktop.client.tools_call(self.calls, "desktop_pointer", args)
            result = grouped_structured_result(reply)
        trace.mark("returned")
        self.ipc(trace, js, before)
        return result


@contextmanager
def driver(mode: str, pid: int, stages: bool, *, title: str = "Keypad") -> Iterator[Driver]:
    with ExitStack() as stack:
        root = Path(stack.enter_context(TemporaryDirectory(dir="/tmp")))
        endpoint = root / "service.sock"
        env = dict(
            environment(),
            XDG_RUNTIME_DIR=str(root),
            TMPDIR=str(root),
            SKY_CUA_SERVICE_SOCKET_PATH=str(endpoint),
            SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH="640",
        )
        if stages:
            env["SKY_CUA_EFFECT_TRACE"] = str(CONTROL / f"{mode}.jsonl")
        if mode == "hidden":
            env["SKY_CUA_AGENT_CURSOR"] = "off"
        if mode == "drawn":
            # macOS 27 keeps the overlay up during capture and draws the cursor
            # into the image. This gives macOS 26 the same image.
            env["SKY_CUA_OVERLAY_HIDE_FOR_CAPTURE"] = "never"
        if mode == "unavailable":
            env["SKY_CUA_OVERLAY_HOST_PATH"] = str(root / "absent")
        peer = stack.enter_context(process(mode, [str(SERVICE), "daemon"], env=env, cwd=root))
        wait_for(endpoint.is_socket, mode + " installed service")
        assert executable(peer) == SERVICE
        client = stack.enter_context(closing(installed_client(env)))
        desktop = Desktop(client, env)
        health = desktop.call("doctor")["readiness"]
        assert all(
            health[key]
            for key in ("can_build_accessibility_tree", "can_capture_screen", "can_send_input")
        ), health
        owner = desktop.window(pid, title)
        cell = None
        js_bytes: list[int] = []
        if mode == "visible":
            cell = stack.enter_context(
                installed_repl(
                    LAUNCHER.parent / "node_repl",
                    INSTALL / "bin/node",
                    root,
                    env,
                    payload_size=js_bytes.append,
                )
            )
            assert cell(
                "Bind installed JS",
                f"""
                const {{sky}} = await import('@heliasar/sky-cua');
                const show = v=>nodeRepl.write(JSON.stringify(v)); let shot;
                const target = {{pid:{pid},window_id:'{owner}'}};
                show((await sky.list_apps()).some(a=>a.pid===target.pid && a.windows.some(w=>w.window_id===target.window_id)))
            """,
            )
        assert service_pid(endpoint) == peer
        yield Driver(desktop, cell, endpoint, owner, peer, js_bytes)


def evaluate(trace: Trace, wanted: list[int], result: Row, moved: bool) -> bool:
    limit = now() + 500_000_000
    hits = ledger()["hits"]
    while result.get("success") and len(hits) < len(wanted) and now() < limit:
        time.sleep(0.002)
        hits = ledger()["hits"]
    if any(d["code"] == "AgentCursorArrivalTimeout" for d in result.get("diagnostics", [])):
        trace.mark("timeout")
    if len(hits) > len(wanted) or (moved and hits):
        trace.mark("extra")
    elif (
        any(not hit["owner"] for hit in hits) or [hit["key"] for hit in hits] != wanted[: len(hits)]
    ):
        trace.mark("wrong_target")
    elif not result.get("success"):
        code = result.get("code")
        if code in ("CuaActionOutcomeUnknown", "SKY_CUA_ACTION_OUTCOME_UNKNOWN") or (
            hits and len(hits) == len(wanted)
        ):
            trace.mark("indeterminate")
        elif code in ("CuaCancelled", "Cancelled", "SKY_CUA_TURN_CANCELLED"):
            trace.mark("cancelled")
        elif code == "SnapshotStale" or not moved:
            trace.mark("refusal")
        else:
            trace.mark("error")
    elif len(hits) != len(wanted) or moved:
        trace.mark("false_success")
    else:
        hit = hits[-1]
        trace.mark("callback", hit["callback"])
        trace.mark("effect", hit["ns"])
        if "cue" in hit:
            trace.mark("cue", hit["cue"])
        trace.mark("verify")
        return True
    return False


def replay(driver: Driver, trace: Trace, mode: str, client: str, case: str, strategy: str) -> None:
    js = client == "js"
    plan = (0, 3, 1, 2) if case == "keypad" else (0,)
    commands: tuple[str, ...] = ()
    wanted: list[int] = []
    with ExitStack() as stack:
        for step in range(1, len(plan) + 1 + int(case == "navigate")):
            trace.step = step
            shot = driver.observe(js, trace)
            if case == "navigate" and step == 2:
                names = [e.get("name") for e in shot["elements"]]
                (choice,) = [i for i, word in enumerate(WORDS) if "Select " + word in names]
                assert choice == ledger()["hits"][0]["choice"]
                key = choice
            else:
                key = plan[step - 1]
            wanted.append(key)
            if step == 1 or strategy == "single":
                commands = tuple(WORDS[i] for i in plan) if strategy == "plan" else (WORDS[key],)
                trace.mark("command")
            name = (
                "Reveal"
                if case == "navigate" and step == 1
                else commands[step - 1 if strategy == "plan" else 0]
            )
            rect = control(shot, "button", name)["bounds"]
            assert rect["space"] == "stream_pixels", rect
            pixels = {"x": rect["x"] + rect["width"] / 2, "y": rect["y"] + rect["height"] / 2}
            if case == "moved":
                command("move")
                trace.mark("moved")
            if mode == "stalled" and step == 1:
                stack.enter_context(stalled(driver.endpoint, trace))
            result = driver.click(js, shot, pixels, trace)
            if not evaluate(trace, wanted, result, case == "moved"):
                break
        trace.mark("response")
    verified = sum(r["event"] == "effect" for r in trace.rows)
    if verified < len(wanted) and len(wanted) < len(plan):
        trace.mark("skipped", count=len(plan) - len(wanted))
    time.sleep(0.15)
    if len(ledger()["hits"]) > verified and not any(
        r["event"] in {"extra", "wrong_target", "indeterminate"} for r in trace.rows
    ):
        trace.mark("late")
    trace.mark("finish")


def run_effects(repetitions: int, *, stages: bool, paired: bool, block: int) -> None:
    install()
    restart_service()
    manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
    assert (
        hashlib.sha256(SERVICE.read_bytes()).hexdigest()
        == manifest["sha256"][str(SERVICE.relative_to(INSTALL))]
    )
    with fixture("Effects", binary="Effects") as pid, ExitStack() as stack:
        bring_forward("Effects", pid)
        drivers = {
            mode: stack.enter_context(driver(mode, pid, stages))
            for mode in ("visible", "hidden", "unavailable")
        }
        visible = drivers["visible"]
        drivers["stalled"] = visible
        state = command("reset")
        metadata = {k: state[k] for k in ("display", "refresh", "thermal")}
        metadata.update(
            seed=SEED,
            width=640,
            element_limit=1500,
            protocol=1,
            stages=stages,
            os=subprocess.check_output(["sw_vers"], text=True),
            permissions=["post_event", "accessibility", "screen_capture"],
            planner="none",
        )
        (EVIDENCE / "conditions.json").write_text(json.dumps(metadata))

        def stacked(case: str) -> bool:
            order = [w["id"] for w in sample()["windows"] if w["pid"] == pid and w["layer"] == 0]
            return len(order) == 2 and order[int(case == "covered")] == visible.owner

        rng = random.Random(SEED + block)
        attempts = []
        for pair in range(repetitions + 1):
            modes = ["visible", "hidden"] if paired else ["visible", "hidden", "unavailable"]
            if pair:
                if not paired:
                    modes.append("stalled")
                rng.shuffle(modes)
            attempts.extend((pair, mode, "mcp", "keypad", "plan") for mode in modes)
            if paired:
                continue
            attempts.append((pair, "visible", "js", "keypad", "plan"))
            if pair:
                attempts.append((pair, "visible", "mcp", "keypad", "single"))
                attempts.append((pair, "visible", "mcp", "navigate", "single"))
        if not paired:
            attempts.extend((1, "visible", "mcp", case, "single") for case in ("covered", "moved"))
        for run, (pair, mode, client, case, strategy) in enumerate(attempts, 1):
            trace = Trace(run)
            trace.mark(
                "attempt",
                pair=pair,
                block=block,
                mode=mode,
                client=client,
                case=case,
                strategy=strategy,
                temperature="warm" if pair else "cold",
                planner="none",
                stages="on" if stages else "off",
            )
            trace.export(TRACE)
        by_daemon: dict[str, list[Trace]] = {k: [] for k in ("visible", "hidden", "unavailable")}
        try:
            for run, (_, mode, client, case, strategy) in enumerate(attempts, 1):
                print("Run", run, mode, client, case, strategy, flush=True)
                if (
                    mode in ("hidden", "unavailable")
                    and visible.endpoint.with_name("agent-cursor.sock").exists()
                ):
                    assert rpc(visible.endpoint, "hide_agent_cursor")["type"] == "hide_agent_cursor"
                state = command(case)
                assert not state["hits"] and state["display"] == metadata["display"]
                # The window server can show the new order a moment after AppKit asked for it.
                wait_for(lambda c=case: stacked(c), f"{case} window order", 3)
                trace = Trace(run)
                by_daemon["visible" if mode == "stalled" else mode].append(trace)
                try:
                    replay(drivers[mode], trace, mode, client, case, strategy)
                finally:
                    trace.export(TRACE)
        finally:
            interrupted = sys.exception()
            for mode, trials in by_daemon.items():
                if not trials:
                    continue
                try:
                    client_driver = drivers[mode]
                    assert service_pid(client_driver.endpoint) == client_driver.peer
                    if mode == "unavailable":
                        assert not client_driver.endpoint.with_name("agent-cursor.sock").exists()
                    if stages:
                        markers = (CONTROL / f"{mode}.jsonl").read_text().splitlines()
                        join_markers(trials, [json.loads(line) for line in markers]).export(TRACE)
                except Exception as error:
                    if interrupted is None:
                        raise
                    interrupted.add_note(f"Could not recover {mode} markers: {error}")
            summary = report(TRACE)
            (EVIDENCE / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True))
            print("Effect outcomes", summary["outcomes"], flush=True)
            metadata["thermal_end"] = ledger()["thermal"]
            (EVIDENCE / "conditions.json").write_text(json.dumps(metadata))
        command("reset")
        shot = visible.desktop.observe(visible.owner)
        visible.desktop.point(shot, control(shot, "button", WORDS[0]))
        if paired:
            assert summary["outcomes"] == {"success": len(attempts)}
            return
        assert summary["outcomes"] == {"success": len(attempts) - 1, "refusal": 1}
        assert summary["groups"]["mcp/moved/single/warm/none/visible"]["failures"] == {"refusal": 1}
