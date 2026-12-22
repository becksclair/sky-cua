"""AppShots of a window that changes while it is read, in the disposable guest.

The fixture records every pair of drawn and Accessibility counters that
existed. An AppShot that claims `verified` with any other pair is a failure.
"""

from __future__ import annotations

import json
import math
import os
import shutil
import subprocess
import tarfile
import tempfile
import time
from collections import Counter
from collections.abc import Callable, Iterator
from contextlib import ExitStack, closing, contextmanager
from pathlib import Path

from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    RUNTIME,
    SERVICE,
    environment,
    install,
    installed_client,
    restart_service,
)
from macos_qa.appshot import rpc
from macos_qa.cua import start_service
from macos_qa.delivery import Desktop, Payload, ToolFailure, appshot_action_fences, save
from macos_qa.overlay import lines
from macos_qa.packaging import Cell, installed_repl
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, fixture, probe, process, sample, wait_for

LOG = EVIDENCE / "Fence.log"
WARMUP = 4
REFUSED = {
    "AppShotRequired",
    "SnapshotStale",
    "ActionRequiresPhysicalInput",
    "AccessibilityUnavailable",
}


def send(operation: str) -> None:
    marker = CONTROL / "Fence"
    staged = marker.with_suffix(".next")
    staged.write_text(operation)
    staged.replace(marker)
    wait_for(lambda: not marker.exists(), operation)


def presses() -> list[tuple[int, int]]:
    return [(row["tag"], row["window"]) for row in lines(LOG) if row["event"] == "pressed"]


def percentiles(times: list[float]) -> Payload:
    ordered = sorted(times)
    if not ordered:
        return {"n": 0, "p50": None, "p95": None}
    rank = {p: ordered[math.ceil(len(ordered) * p / 100) - 1] for p in (50, 95)}
    return {"n": len(ordered), "p50": round(rank[50], 1), "p95": round(rank[95], 1)}


@contextmanager
def scene(*look: str) -> Iterator[tuple[int, int]]:
    LOG.unlink(missing_ok=True)
    with fixture("Fence", *look, binary="Fence") as pid:
        wait_for(lambda: sample()["front"] == pid, "fixture focus")
        ready = lines(LOG)[0]
        assert ready["pid"] == pid
        yield pid, ready["window"]


def judge(rows: list[Payload], ledger: list[Payload]) -> Payload:
    """Compare every claim with the states that existed."""
    existed = {(r["pixels"], r["semantics"]) for r in ledger if r["event"] == "state"}
    result: Payload = {}
    for phase in dict.fromkeys(r["phase"] for r in rows if "ms" in r):
        group = [r for r in rows if r["phase"] == phase and "ms" in r]
        shots = [r for r in group if "code" not in r]
        mixed = [r for r in shots if (r["pixels"], r["semantics"]) not in existed]
        verified = [r for r in shots if r["observation"]["confidence"] == "verified"]
        assert not [r for r in verified if r in mixed], (phase, verified)
        for row in shots:
            status = row["observation"]
            claim = status["confidence"] == "verified"
            assert claim == (not status.get("causes")) == (row["consistency"] == "stable"), row
        result[phase] = {
            **percentiles([r["ms"] for r in group]),
            "verified": len(verified),
            "mixed_but_unverified": len(mixed),
            "refused": dict(Counter(r["code"] for r in group if "code" in r)),
            "reads": sum(1 + len(r["observation"].get("rejected", [])) for r in shots),
            "causes": dict(Counter(c for r in shots for c in r["observation"].get("causes", []))),
            "rejected": dict(
                Counter(c for r in shots for c in r["observation"].get("rejected", []))
            ),
        }
    return result


def fresh() -> None:
    """The confirming screenshot shows each change made before its request."""
    with scene() as (pid, window):
        output = probe(
            "preview_sample",
            FENCE_PID=str(pid),
            FENCE_WINDOW=str(window),
            FENCE_COMMAND=str(CONTROL / "Fence"),
        )
    rows = json.loads(next(x for x in output.splitlines() if x.startswith("SAMPLES "))[8:])
    save("fence-fresh", {"rows": rows})
    # A repaint is a continuity and a count. An older image equals no frame
    # or an older one.
    late = [r for r in rows if not r["matched"] or r["matched"][1] <= r["before"][1]]
    print("fresh", json.dumps({**percentiles([r["ms"] for r in rows]), "late": late}), flush=True)
    assert len(rows) == 30 and not late


def native() -> None:
    rows_path = EVIDENCE / "fence-native.jsonl"
    with scene() as (pid, window):
        probe(
            "observation_fence",
            FENCE_PID=str(pid),
            FENCE_WINDOW=str(window),
            FENCE_COMMAND=str(CONTROL / "Fence"),
            FENCE_ROWS=str(rows_path),
        )
        rows, ledger = lines(rows_path), lines(LOG)
    result = judge(rows, ledger)
    save("fence-native", result)
    for phase, summary in result.items():
        print(phase, json.dumps(summary), flush=True)
    check_native(result, rows, ledger, window)


def check_native(result: Payload, rows: list[Payload], ledger: list[Payload], window: int) -> None:
    # Both halves of the check have to be exercised.
    assert result["steady"]["verified"] >= 30, result["steady"]
    assert sum(phase["mixed_but_unverified"] for phase in result.values()) > 0
    # Too few late changes inside a read would leave its end untested.
    assert result["late"]["rejected"].get("frame_changed", 0) >= 15, result["late"]
    assert result["bare"]["verified"] == 0
    assert set(result["bare"]["causes"]) == {"frame_fence_unavailable", "semantics_unconfirmed"}
    for phase, cause in (("move", "window_changed"), ("sheet", "attachments_changed")):
        assert result[phase]["rejected"].get(cause), (phase, result[phase])
    for phase in ("sheet", "replace", "twin", "after-input"):
        assert result[phase]["verified"] == 0, phase
    assert "effect_unconfirmed" in result["after-input"]["causes"]
    check_inputs(result, rows)
    check_moves(rows, ledger)

    outcomes = {row["phase"]: row["press"] for row in rows if "press" in row}
    assert outcomes["superseded"] == "SnapshotStale", outcomes
    assert {outcomes["held"], outcomes["current"]}.isdisjoint(REFUSED), outcomes
    effects = [(r["tag"], r["window"]) for r in ledger if r["event"] == "pressed"]
    assert effects == [(1, window)] * 3, (outcomes, effects)
    assert [r["window"] for r in ledger if r["event"] == "renamed"] == [window]
    assert rows[-1] == {"phase": "end", "captures": 0}


def check_moves(rows: list[Payload], ledger: list[Payload]) -> None:
    """Each AppShot of a moving window has to show where the window went."""
    # The last move came between reads, to make the refused click stale.
    *moves, _ = [row["x"] for row in ledger if row["event"] == "move"]
    for row, x in zip((r for r in rows if r["phase"] == "move"), moves, strict=True):
        assert row.get("code") == "SnapshotStale" or row["x"] == x, (row, x)


def check_inputs(result: Payload, rows: list[Payload]) -> None:
    """What each input left behind, starting from a window that had none."""
    acts = {row["phase"]: row for row in rows if "press" in row}
    unsettled = {p: r["causes"].get("effect_unconfirmed", 0) for p, r in result.items()}
    for phase in ("clean", "after-refusal", "settled"):
        assert result[phase]["verified"] > 0 and not unsettled[phase], (phase, result[phase])
    assert acts["click-refused"]["press"] in REFUSED, acts
    # An answered click is a posted event without a readback.
    assert acts["click"]["press"] not in REFUSED, acts
    assert result["after-click"]["verified"] == 0, result["after-click"]
    assert unsettled["after-click"] == result["after-click"]["n"], result["after-click"]
    assert acts["checked"]["effect"]["outcome"] == "verified", acts


def chrome() -> None:
    """Ordinary title bar buttons. A window that cannot verify must still read."""
    rows_path = EVIDENCE / "fence-chrome.jsonl"
    with scene("chrome") as (pid, window):
        probe(
            "observation_fence",
            FENCE_CHROME="1",
            FENCE_PID=str(pid),
            FENCE_WINDOW=str(window),
            FENCE_COMMAND=str(CONTROL / "Fence"),
            FENCE_ROWS=str(rows_path),
        )
        result = judge(lines(rows_path), lines(LOG))
    save("fence-chrome", result)
    print(json.dumps(result), flush=True)
    assert result["chrome"]["n"] == 20 and not result["chrome"]["refused"]


class Mcp:
    name = "mcp"

    def __init__(self, desktop: Desktop, window: int):
        self.desktop, self.window = desktop, window

    def observe(self) -> Payload:
        try:
            return self.desktop.observe(self.window)
        except ToolFailure as error:
            assert error.result.get("code") == "SnapshotStale", error
            return {"code": "SnapshotStale"}

    def press(self, shot: Payload) -> Payload | None:
        """`None` when sent, otherwise the refusal as the caller saw it."""
        button = next(e for e in shot["elements"] if e.get("name") == "Count")
        try:
            self.desktop.call(
                "desktop_pointer",
                operation="click",
                element_index=button["element_index"],
                **appshot_action_fences(shot),
            )
        except ToolFailure as error:
            refusal = {k: error.result.get(k) for k in ("code", "reason", "message")}
            if fresh := error.result.get("fresh_appshot"):
                refusal["fresh"] = fresh["observation"]
            return refusal
        return None


class JavaScript:
    name = "js"

    def __init__(self, cell: Cell, pid: int, window: int):
        self.cell = cell
        target = {"pid": pid, "window_id": str(window)}
        cell(
            "Connect",
            "const {sky}=await import('@heliasar/sky-cua');"
            "const show=value=>nodeRepl.write(JSON.stringify(value)); let shot;"
            f"const target={json.dumps(target)};show(target);",
        )

    def observe(self) -> Payload:
        shot = self.cell(
            "Observe",
            "show(await sky.get_app_state({request_id:'fence',target})"
            ".then(s=>(shot=s,s.appshot),e=>({code:e.code,message:e.message})))",
        )
        return shot if "code" in shot else {**shot, **shot["semantic_projection"]}

    def press(self, shot: Payload) -> Payload | None:
        button = next(e for e in shot["elements"] if e.get("name") == "Count")
        return self.cell(
            "Press",
            f"show(await sky.press({{observation:shot.observation,"
            f"element_index:{button['element_index']}}})"
            ".then(()=>null,e=>({code:e.code,message:e.message})))",
        )


def caller(client: Mcp | JavaScript, window: int) -> Payload:
    """One caller's statuses, with effects counted by the fixture."""

    def causes(shot: Payload) -> set[str]:
        assert "code" not in shot, shot
        status = shot["observation"]
        assert status["confidence"] == "unverified" and status["reuse"] == "revalidate", status
        assert shot["consistency"] == "partial"
        return set(status["causes"])

    def settled() -> list[tuple[int, int]]:
        time.sleep(0.4)
        return presses()

    record: Payload = {}
    before = len(presses())
    shot = client.observe()
    assert {"frame_fence_unavailable", "semantics_unconfirmed"} <= causes(shot), shot
    refusal = client.press(shot)
    assert refusal is None, refusal
    wait_for(lambda: len(presses()) == before + 1, "one press")
    shot = client.observe()
    # The press returned, and without a preview nothing could show its effect.
    assert "frame_fence_unavailable" in causes(shot), shot
    assert "effect_unconfirmed" not in causes(shot), shot
    record["after_input"] = shot["observation"]

    send("arm move")
    moved = client.observe()
    record["move"] = moved.get("observation", moved)
    if "code" not in moved:
        causes(moved)
        assert "window_changed" in moved["observation"]["rejected"]
        assert moved["bounds"]["x"] == [r["x"] for r in lines(LOG) if r["event"] == "move"][-1]

    send("arm sheet")
    covered = client.observe()
    record["sheet"] = covered.get("observation", covered)
    time.sleep(0.5)
    if "code" not in covered:
        causes(covered)
        refusal = client.press(covered)
        record["sheet_press"] = refusal
        assert refusal and refusal["code"] in REFUSED, record
    send("dismiss")
    time.sleep(0.5)

    # The same title and bounds in the same process. Only the ID differs.
    send("twin")
    time.sleep(0.3)
    twin = client.observe()
    record["twin"] = twin.get("observation", twin)
    if "code" not in twin:
        # The press refused under the sheet sent nothing, so it left no doubt.
        assert "effect_unconfirmed" not in causes(twin), twin
        if any(e.get("name") == "Count" for e in twin["elements"]):
            record["twin_press"] = client.press(twin)
    send("untwin")
    effects = settled()[before:]
    assert set(effects) == {(1, window)} and len(effects) <= 2, effects
    assert len(effects) == 1 + (record.get("twin_press", "unsent") is None), (effects, record)

    shot = client.observe()
    causes(shot)
    save(f"fence-{client.name}", record)
    print(client.name, json.dumps(record), flush=True)
    return shot


def resumed(client: Mcp | JavaScript, shot: Payload) -> None:
    """A new service process cannot vouch for an older observation."""
    before = presses()
    if isinstance(client, JavaScript):
        assert client.cell("Reconnect", "show((await sky.list_apps()).length>0)")
    refusal = client.press(shot)
    save(f"fence-{client.name}-restart", {"refusal": refusal})
    print(client.name, "after a restart:", json.dumps(refusal), flush=True)
    assert refusal, "an observation from the previous service was accepted"
    # MCP refuses the AppShot before the action and returns a new one.
    expected = ("AppShotRequired", "stale") if client.name == "mcp" else ("SnapshotStale", None)
    assert (refusal["code"], refusal.get("reason")) == expected, refusal
    time.sleep(0.4)
    assert presses() == before
    assert "code" not in client.observe()
    raw = list((RUNTIME / "sky-cua/captures").glob("*"))
    assert not raw, raw


@contextmanager
def service() -> Iterator[None]:
    """The installed service as a child, so that it has this runner's grants."""
    with process("fence-service", [str(SERVICE), "daemon"], env=environment(), cwd=RUNTIME) as peer:
        wait_for((RUNTIME / "service.sock").is_socket, "installed service")
        assert start_service("cua") == peer
        yield


def installed() -> None:
    install()
    restart_service()
    env = environment()
    for kind in (Mcp, JavaScript):
        with ExitStack() as stack:
            pid, window = stack.enter_context(scene())
            with service():
                if kind is Mcp:
                    mcp = stack.enter_context(closing(installed_client(env)))
                    client = Mcp(Desktop(mcp, env), window)
                else:
                    repl = installed_repl(
                        LAUNCHER.parent / "node_repl", INSTALL / "bin/node", RUNTIME, env
                    )
                    client = JavaScript(stack.enter_context(repl), pid, window)
                shot = caller(client, window)
            with service():
                resumed(client, shot)


def latency(repetitions: int = 5) -> None:
    """The same covered route on the base release and on this build, alternating."""
    if repetitions < 1:
        raise ValueError("appshot-fence needs at least one warm repetition")
    package = "sky-cua-darwin-arm64"
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir="/tmp")))
        pid, window = stack.enter_context(scene())
        endpoints: dict[str, Path] = {}
        for name, archive in (("base", "fence-base"), ("head", package)):
            folder = root / name
            folder.mkdir()
            with tarfile.open(BUILD / f"{archive}.tar.gz") as bundle:
                bundle.extractall(folder, filter="data")
            release = folder / package
            runtime = folder / "run"
            runtime.mkdir(mode=0o700)
            endpoints[name] = runtime / "service.sock"
            env = {
                "PATH": "/usr/bin:/bin",
                "HOME": str(folder),
                "TMPDIR": str(runtime),
                "XDG_RUNTIME_DIR": str(runtime),
                "SKY_CUA_SERVICE_SOCKET_PATH": str(endpoints[name]),
                "SKY_CUA_PHONE_DIRECT": "0",
                "RUST_LOG": "info,sky_cua_service::daemon::observation=debug",
            }
            binary = release / SERVICE.relative_to(INSTALL)
            stack.enter_context(
                process(f"fence-{name}", [str(binary), "daemon"], env=env, cwd=runtime)
            )
            wait_for(endpoints[name].is_socket, f"{name} service")
        times: dict[str, list[float]] = {name: [] for name in endpoints}
        failures: Counter[str] = Counter()
        base_has_observation: bool | None = None
        if repetitions > 5:
            # A benchmark needs an idle guest, which takes minutes after it starts.
            wait_for(lambda: os.getloadavg()[0] < 3, "an idle guest", 420)
        started = {"time": time.time(), "load": os.getloadavg()}
        for index in range(WARMUP + repetitions):
            for name in sorted(endpoints, reverse=bool(index % 2)):
                start = time.monotonic()
                reply = rpc(
                    endpoints[name],
                    "appshot_capture",
                    request_id=f"{name}-{index}",
                    target={"pid": pid, "window_id": str(window)},
                )
                elapsed = (time.monotonic() - start) * 1000
                if reply["type"] != "appshot_capture":
                    failures[f"{name}/{reply.get('code')}"] += 1
                    continue
                status = reply["result"]["appshot"].get("observation")
                if name == "head":
                    assert isinstance(status, dict), (name, status)
                else:
                    assert status is None or isinstance(status, dict), (name, status)
                    has_observation = status is not None
                    if base_has_observation is None:
                        base_has_observation = has_observation
                    else:
                        assert base_has_observation == has_observation, (
                            name,
                            base_has_observation,
                            status,
                        )
                # The first four warm each service's window and capture caches.
                if index >= WARMUP:
                    times[name].append(elapsed)
                time.sleep(0.02)
        result = {name: percentiles(values) for name, values in times.items()}
        result["paired_added"] = percentiles(
            [head - base for base, head in zip(times["base"], times["head"], strict=False)]
        )
        ended = {"time": time.time(), "load": os.getloadavg()}
        receipt = {
            **result,
            "base_has_observation": base_has_observation,
            "failures": failures,
            "started": started,
            "ended": ended,
        }
        save("fence-latency", {**receipt, "raw": times})
        print("latency", json.dumps(receipt), flush=True)
        assert not failures
        assert len(times["base"]) == len(times["head"]) == repetitions


def run_fence(
    check: Callable[[str, Callable[[], None]], None],
    repetitions: int = 5,
) -> None:
    print(subprocess.check_output(["sw_vers"], text=True), flush=True)
    check("fence-fresh", fresh)
    check("fence-native", native)
    shutil.copy2(LOG, EVIDENCE / "fence-native-ledger.log")
    check("fence-chrome", chrome)
    check("fence-installed", installed)
    check("fence-latency", lambda: latency(repetitions))
