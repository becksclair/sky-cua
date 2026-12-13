"""Session presence power assertions, compared against independent pmset listings by PID."""

from __future__ import annotations

import json
import os
import plistlib
import re
import signal
import subprocess
import tempfile
import time
from collections.abc import Iterator
from contextlib import ExitStack, closing, contextmanager
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from live_desktop_smoke import grouped_structured_result
from macos_qa.probes import BUILD, EVIDENCE, wait_for

ASSERTION_NAME = "sky-cua desktop task active"
DISPLAY = "PreventUserIdleDisplaySleep"
SYSTEM = "PreventUserIdleSystemSleep"
IDLE_SECS = 3
LISTING = re.compile(r"pid (\d+)\([^)]*\): \[0x[0-9a-fA-F]+\] \S+ (\w+) named: \"([^\"]*)\"")

Payload = dict[str, Any]
steps: list[Payload] = []


def assertions(pid: int) -> list[str]:
    """sky-cua assertion types powerd lists for `pid`, duplicates included."""
    listing = subprocess.check_output(["pmset", "-g", "assertions"], text=True, timeout=10)
    return sorted(
        kind
        for owner, kind, name in LISTING.findall(listing)
        if int(owner) == pid and name == ASSERTION_NAME
    )


def record(label: str, pid: int, expected: list[str], **observed: Any) -> None:
    actual = assertions(pid)
    steps.append({"step": label, "pid": pid, "pmset": actual, "expected": expected, **observed})
    (EVIDENCE / "presence.json").write_text(json.dumps(steps, indent=2))
    assert actual == sorted(expected), f"{label}: pmset lists {actual}, expected {expected}"


def held(status: Payload) -> list[str]:
    return sorted(
        [DISPLAY] * bool(status["lock_inhibited"]) + [SYSTEM] * bool(status["suspend_inhibited"])
    )


class Service:
    def __init__(self, root: Path, *, enabled: bool):
        self.root = root
        self.socket = root / "service.sock"
        env = {k: v for k, v in os.environ.items() if not k.startswith(("SKY_CUA_", "XDG_"))}
        for key in ("HOME", "XDG_RUNTIME_DIR", "XDG_CACHE_HOME", "XDG_STATE_HOME", "TMPDIR"):
            path = root / key
            path.mkdir(mode=0o700, exist_ok=True)
            env[key] = str(path)
        env.update(
            SKY_CUA_SERVICE_PATH=str(BUILD / "sky-cua-service"),
            SKY_CUA_SERVICE_SOCKET_PATH=str(self.socket),
            SKY_CUA_OVERLAY_HOST_PATH=str(BUILD / "sky-cua-overlay-host"),
            SKY_CUA_PHONE_DIRECT="0",
            RUST_LOG="info,sky_cua_service=debug",
        )
        if enabled:
            # Leave unlock, relock and both inhibitors at their defaults.
            env.update(
                SKY_CUA_PRESENCE_ENABLED="1",
                SKY_CUA_PRESENCE_IDLE_RELEASE_SECS=str(IDLE_SECS),
            )
        self.env = env
        self.proc: subprocess.Popen[bytes] | None = None

    def start(self, log: str) -> int:
        self.socket.unlink(missing_ok=True)
        with (EVIDENCE / f"{log}.log").open("ab") as out:
            self.proc = subprocess.Popen(
                [str(BUILD / "sky-cua-service"), "daemon"],
                stdout=out,
                stderr=subprocess.STDOUT,
                env=self.env,
                cwd=self.root,
            )
        wait_for(self.socket.is_socket, "daemon socket")
        return self.proc.pid

    def stop(self, sig: int) -> int:
        assert self.proc is not None
        pid = self.proc.pid
        self.proc.send_signal(sig)
        self.proc.wait(timeout=10)
        self.proc = None
        return pid

    def cli(self, *args: str) -> Payload:
        output = subprocess.check_output(
            [str(BUILD / "sky-cua-client"), *args], env=self.env, cwd=self.root, timeout=20
        )
        return json.loads(output)

    def cli_error(self, *args: str) -> str:
        result = subprocess.run(
            [str(BUILD / "sky-cua-client"), *args],
            env=self.env,
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=20,
        )
        assert result.returncode != 0, result.stdout
        return result.stdout + result.stderr

    def status(self) -> Payload:
        return self.cli("session-presence", "status")


def status_of(reply: Payload) -> Payload:
    return reply.get("status", reply)


@contextmanager
def service(*, enabled: bool) -> Iterator[Service]:
    with tempfile.TemporaryDirectory(dir="/tmp") as root:
        svc = Service(Path(root), enabled=enabled)
        try:
            yield svc
        finally:
            if svc.proc is not None:
                svc.stop(signal.SIGTERM)


def mcp_call(client: McpClient, number: int, tool: str, args: Payload) -> Payload:
    response = client.tools_call(number, tool, args)
    result = grouped_structured_result(response)
    (EVIDENCE / f"presence-mcp-{number}-{tool}.json").write_text(
        json.dumps({"args": args, "result": result, "error": response.get("isError")}, indent=2)
    )
    assert not response.get("isError"), result
    return result


def explicit_cli_and_mcp(svc: Service) -> None:
    pid = svc.start("presence-daemon")
    record("before any request", pid, [])

    status = status_of(svc.status())
    assert status["backend"] == "macos-power-assertion", status
    assert status["supported"] and not status["unlock_supported"] and status["locked"] is None
    record("status is read-only", pid, [], status=status)

    doctor = svc.cli("doctor")
    (EVIDENCE / "presence-doctor.json").write_text(json.dumps(doctor, indent=2))
    report = doctor.get("report", doctor)
    presence = report["session_presence"]
    assert presence["backend"] == "macos-power-assertion"
    assert presence["inhibit_lock"]["ok"] and presence["inhibit_suspend"]["ok"]
    assert not presence["unlock"]["ok"] and not presence["lock_state_readable"]["ok"]
    assert report["readiness"]["can_inhibit_presence"]
    assert not report["readiness"]["can_unlock_session"]
    record("doctor is read-only", pid, [], doctor=presence)

    ensured = status_of(svc.cli("session-presence", "hold"))
    assert held(ensured) == [DISPLAY, SYSTEM], ensured
    # Unlock is never performed; when requested, the detail says it was skipped.
    assert not ensured["unlock_supported"] and ensured["locked"] is None
    record("explicit CLI hold", pid, [DISPLAY, SYSTEM], status=ensured)
    again = status_of(svc.cli("session-presence", "hold"))
    record("repeated hold does not duplicate", pid, [DISPLAY, SYSTEM], status=again)
    record("status during hold", pid, held(status_of(svc.status())))

    released = status_of(svc.cli("session-presence", "release"))
    assert held(released) == [], released
    record("explicit CLI release", pid, [], status=released)

    display_only = status_of(svc.cli("session-presence", "hold", "--no-inhibit-suspend"))
    record("display-only hold is independent", pid, [DISPLAY], status=display_only)
    widened = status_of(svc.cli("session-presence", "hold"))
    record("widened hold adds only system", pid, [DISPLAY, SYSTEM], status=widened)
    relock = status_of(svc.cli("session-presence", "release", "--relock"))
    assert "relock requested but skipped" in relock["detail"], relock
    record("release with relock never locks", pid, [], status=relock)

    client = McpClient([str(BUILD / "sky-cua-client"), "mcp"], base_env=svc.env, cwd=svc.root)
    with closing(client):
        client.initialize()
        before = mcp_call(client, 2, "status", {"component": "session_presence"})
        record("MCP status", pid, [], status=before)
        hold = mcp_call(
            client, 3, "session_presence", {"operation": "hold", "inhibit_suspend": False}
        )
        record("MCP hold display only", pid, [DISPLAY], status=hold)
        during = mcp_call(client, 4, "status", {"component": "session_presence"})
        assert held(during) == [DISPLAY], during
        record("MCP status agrees with pmset", pid, [DISPLAY], status=during)
        release = mcp_call(client, 5, "session_presence", {"operation": "release"})
        record("MCP release", pid, [], status=release)
        # A graceful EOF sends BrowserClientDisconnected, which must not reacquire.
        assert client.proc.stdin is not None
        client.proc.stdin.close()
        client.proc.wait(timeout=10)
        time.sleep(0.5)
        record("MCP graceful EOF does not reacquire", pid, [])


def automatic_idle_expiry(svc: Service) -> None:
    assert svc.proc is not None
    pid = svc.proc.pid
    svc.cli("list-windows")
    record("desktop task acquires automatically", pid, [DISPLAY, SYSTEM])
    svc.cli("list-windows")
    record("second task does not duplicate", pid, [DISPLAY, SYSTEM])

    # Read-only polls must not keep the hold alive past the idle window.
    deadline = time.monotonic() + IDLE_SECS + 4
    while time.monotonic() < deadline and assertions(pid):
        svc.status()
        svc.cli("health")
        time.sleep(0.5)
    record("idle expiry despite status and health polls", pid, [])
    assert (
        "session presence released after idle timeout"
        in (EVIDENCE / "presence-daemon.log").read_text()
    )
    record("status after idle expiry", pid, held(status_of(svc.status())))


def process_exit_and_restart(svc: Service) -> None:
    held_status = status_of(svc.cli("session-presence", "hold"))
    assert svc.proc is not None
    old = svc.proc.pid
    record("held before SIGKILL", old, held(held_status))
    svc.stop(signal.SIGKILL)
    record("killed daemon leaves no assertion", old, [])

    new = svc.start("presence-daemon-restart")
    status = status_of(svc.status())
    assert held(status) == [], status
    record("restarted daemon owns nothing", new, [], status=status)

    status_of(svc.cli("session-presence", "hold"))
    record("restarted daemon holds again", new, [DISPLAY, SYSTEM])
    svc.stop(signal.SIGTERM)
    record("terminated daemon leaves no assertion", new, [])


def disabled_gate() -> None:
    with service(enabled=False) as svc:
        pid = svc.start("presence-daemon-disabled")
        error = svc.cli_error("session-presence", "hold")
        assert "SKY_CUA_PRESENCE_ENABLED" in error, error
        svc.cli("list-windows")
        record("disabled daemon refuses and never asserts", pid, [], error=error.strip())


def direct_service_cli() -> None:
    output = subprocess.check_output(
        [str(BUILD / "sky-cua-service"), "session-presence", "status"], text=True, timeout=20
    )
    status = json.loads(output)
    assert status["backend"] == "macos-power-assertion" and not held(status), status
    steps.append({"step": "direct service status", "status": status})


def launch_services_env() -> None:
    """Whether open(1) forwards the caller's environment, as the installed client relies on."""
    with tempfile.TemporaryDirectory(dir="/tmp") as root:
        contents = Path(root) / "PresenceEnvProbe.app/Contents"
        (contents / "MacOS").mkdir(parents=True)
        marker = Path(root) / "env.txt"
        script = contents / "MacOS/PresenceEnvProbe"
        script.write_text(f'#!/bin/sh\nprintf %s "$SKY_CUA_PRESENCE_ENABLED" > "{marker}"\n')
        script.chmod(0o755)
        (contents / "Info.plist").write_bytes(
            plistlib.dumps(
                {
                    "CFBundleName": "PresenceEnvProbe",
                    "CFBundleExecutable": "PresenceEnvProbe",
                    "CFBundlePackageType": "APPL",
                    "CFBundleIdentifier": "org.sky-cua.qa.PresenceEnvProbe",
                }
            )
        )
        env = {**os.environ, "SKY_CUA_PRESENCE_ENABLED": "1"}
        subprocess.run(
            ["/usr/bin/open", "-n", "-g", str(contents.parent), "--args", "daemon"],
            env=env,
            check=True,
            timeout=10,
        )
        wait_for(marker.exists, "Launch Services probe to start")
        time.sleep(0.5)
        forwarded = marker.read_text() == "1"
        steps.append({"step": "open(1) forwards caller env", "forwarded": forwarded})
        (EVIDENCE / "presence.json").write_text(json.dumps(steps, indent=2))
        assert forwarded, "open(1) did not forward SKY_CUA_PRESENCE_ENABLED"


def verify_presence() -> None:
    try:
        with ExitStack() as stack:
            svc = stack.enter_context(service(enabled=True))
            explicit_cli_and_mcp(svc)
            automatic_idle_expiry(svc)
            process_exit_and_restart(svc)
        disabled_gate()
        direct_service_cli()
        launch_services_env()
        steps.append(
            {
                "step": "hardware sleep",
                "result": "not run: the guest VM has no physical display or system sleep to observe",
            }
        )
    finally:
        (EVIDENCE / "presence.json").write_text(json.dumps(steps, indent=2))
    print(json.dumps(steps, indent=2), flush=True)
