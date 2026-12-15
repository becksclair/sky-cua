"""desktop_launch_app on macOS through the installed MCP client, guest only.

Throwaway Launch Services fixtures record every process start beside their
bundles, so launch counts, pids and button presses are read independently of
the service. Window identity and the front process come from the window
server through the stock Fixture. The installed package lives under the
guest's real home so its privacy grants appear in System Settings.
"""

from __future__ import annotations

import ctypes
import hashlib
import json
import os
import plistlib
import shutil
import subprocess
import tarfile
import time
from collections.abc import Iterator
from contextlib import closing, contextmanager
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from _plugin_bundle import DARWIN_ARM64, DARWIN_SERVICE
from macos_qa.packaging import quit_service
from macos_qa.packaging import service_pid as socket_pid
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, Results, sample, wait_for

HOME = Path("/Users/admin")
INSTALL = HOME / ".local/share/sky-cua"
SERVICE = INSTALL / "bin/runtimes" / DARWIN_ARM64 / DARWIN_SERVICE
LAUNCHER = HOME / ".local/bin/sky-cua-client"
CONFIG = HOME / ".config/sky-cua/sky-cua.toml"
RUNTIME = Path("/tmp/sky-launch")
PREFIX = "org.sky-cua.qa.launch."
LSREGISTER = Path(
    "/System/Library/Frameworks/CoreServices.framework/Frameworks/"
    "LaunchServices.framework/Support/lsregister"
)
Payload = dict[str, Any]


def save(label: str, data: Any) -> None:
    (EVIDENCE / f"launch-{label}.json").write_text(json.dumps(data, indent=2, default=str))


def executable(pid: int) -> str:
    buffer = ctypes.create_string_buffer(4096)
    length = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, buffer, len(buffer))
    return os.fsdecode(buffer.value) if length > 0 else ""


def pids_running(path: Path) -> list[int]:
    libproc = ctypes.CDLL("/usr/lib/libproc.dylib")
    count = libproc.proc_listallpids(None, 0)
    buffer = (ctypes.c_int * (count + 64))()
    written = libproc.proc_listallpids(buffer, ctypes.sizeof(buffer))
    target = str(path.resolve())
    return sorted(pid for pid in buffer[:written] if pid > 0 and executable(pid) == target)


def bundle(role: str, folder: Path = CONTROL) -> Path:
    app = folder / f"{role}.app"
    (app / "Contents/MacOS").mkdir(parents=True, exist_ok=True)
    shutil.copy2(BUILD / "LaunchFixture", app / "Contents/MacOS" / role)
    (app / "Contents/Info.plist").write_bytes(
        plistlib.dumps(
            {
                "CFBundleName": role,
                "CFBundleExecutable": role,
                "CFBundlePackageType": "APPL",
                "CFBundleIdentifier": PREFIX + role.split("-")[0],
            }
        )
    )
    subprocess.run([LSREGISTER, "-f", app], check=True, timeout=30)
    return app


def launches(folder: Path = CONTROL) -> list[Payload]:
    log = folder / "launches.log"
    if not log.exists():
        return []
    return [json.loads(line) for line in log.read_text().splitlines() if line]


def window_rows(pid: int) -> list[Payload]:
    return [w for w in sample()["windows"] if w["pid"] == pid and w["layer"] == 0]


def install() -> None:
    package = f"sky-cua-{DARWIN_ARM64}"
    staged = json.loads(
        subprocess.check_output(
            ["tar", "-xOzf", BUILD / f"{package}.tar.gz", f"{package}/RELEASE.json"], timeout=30
        )
    )
    current = INSTALL / "RELEASE.json"
    if current.exists() and json.loads(current.read_text())["sha256"] == staged["sha256"]:
        print("launch: reusing the installed package", flush=True)
        return
    work = CONTROL / "package"
    work.mkdir()
    with tarfile.open(BUILD / f"{package}.tar.gz") as archive:
        archive.extractall(work, filter="data")
    subprocess.run(
        [BUILD / "bin/python3.12", "-B", work / package / "install.py", "install"],
        cwd=work,
        env=environment(),
        check=True,
        timeout=60,
    )
    print("launch: installed the staged package", flush=True)


def environment() -> dict[str, str]:
    RUNTIME.mkdir(mode=0o700, exist_ok=True)
    return {
        "PATH": "/usr/bin:/bin",
        "HOME": str(HOME),
        "TMPDIR": str(RUNTIME),
        "XDG_RUNTIME_DIR": str(RUNTIME),
        "SKY_CUA_SERVICE_SOCKET_PATH": str(RUNTIME / "service.sock"),
        "SKY_CUA_PHONE_DIRECT": "0",
        "SKY_CUA_SURFACES": "desktop",
        "SKY_CUA_REPO_ROOT": str(INSTALL),
    }


def set_opt_in(enabled: bool | None) -> None:
    if enabled is None:
        CONFIG.unlink(missing_ok=True)
        return
    CONFIG.parent.mkdir(parents=True, exist_ok=True)
    CONFIG.write_text(f"macos_app_launch = {str(enabled).lower()}\n")


def installed_client(env: dict[str, str]) -> McpClient:
    return McpClient([str(LAUNCHER), "mcp"], cwd=RUNTIME, base_env=env, gate_deploy=False)


class Session:
    """One installed MCP client process; tools/list is fixed at its start."""

    def __init__(self, label: str, *, model_width: int | None = None):
        self.label = label
        self.number = 100
        env = environment()
        if model_width is not None:
            env["SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH"] = str(model_width)
        self.client = installed_client(env)
        self.client.initialize()
        self.tools = {tool["name"]: tool for tool in self.client.tools_list()}
        save(f"{label}-tools", sorted(self.tools))

    def call(self, tool: str, arguments: Payload) -> tuple[bool, Payload]:
        self.number += 1
        response = self.client.tools_call(self.number, tool, arguments)
        structured = response.get("structuredContent") or {}
        result = structured.get("result", structured) if isinstance(structured, dict) else {}
        save(
            f"{self.label}-{self.number}-{tool}",
            {"args": arguments, "error": response.get("isError"), "result": result},
        )
        return bool(response.get("isError")), result

    def launch(self, bundle_id: str) -> tuple[bool, Payload]:
        return self.call("desktop_launch_app", {"bundle_id": bundle_id})

    def grants(self) -> set[str]:
        error, report = self.call("doctor", {})
        assert not error
        checks = {item["name"]: item["ok"] for item in report["checks"]}
        grants = set()
        for name, capability in (
            ("accessibility", "can_build_accessibility_tree"),
            ("screen_capture", "can_capture_screen"),
            ("post_event", "can_send_input"),
        ):
            granted = checks[f"{name}_permission"]
            assert isinstance(granted, bool) and report["readiness"][capability] is granted
            if granted:
                grants.add(name)
        return grants

    def close(self) -> None:
        self.client.close()


@contextmanager
def session(label: str) -> Iterator[Session]:
    live = Session(label)
    with closing(live):
        yield live


def reason(result: Payload) -> str | None:
    for diagnostic in result.get("diagnostics") or []:
        if diagnostic.get("code") == "DestinationAppShotUnavailable":
            return json.loads(diagnostic.get("details") or "{}").get("reason")
    return None


def service_pid() -> int:
    return socket_pid(RUNTIME / "service.sock")


def restart_service() -> None:
    """Stop a service left by an earlier run so grants are read by a new process."""
    endpoint = RUNTIME / "service.sock"
    try:
        pid = service_pid()
    except (FileNotFoundError, ConnectionRefusedError):
        return
    if executable(pid) == str(SERVICE):
        quit_service(endpoint, SERVICE, pid)
        print(f"launch: stopped previous service {pid}", flush=True)


def run_app_launch(report: Results) -> None:
    install()
    restart_service()
    set_opt_in(None)
    apps = {role: bundle(role) for role in ("Window", "NoWindow", "Decoy", "Late")}
    twins = [bundle("Twin", CONTROL / f"twin-{index}") for index in (1, 2)]
    state: Payload = {}
    try:
        with session("default") as default:
            peer = service_pid()
            state["service"] = {"pid": peer, "executable": executable(peer)}
            assert state["service"]["executable"] == str(SERVICE), state
            state["service"]["sha256"] = hashlib.sha256(SERVICE.read_bytes()).hexdigest()
            state["grants"] = sorted(default.grants())
            print(f"launch: service {peer}, grants {state['grants']}", flush=True)
            report.check("launch_withdrawn_by_default", lambda: withdrawn(default, apps))

        set_opt_in(True)
        with session("enabled") as enabled:
            report.check("launch_bundle_only_surface", lambda: bundle_only(enabled))
            report.check("launch_refusals_launch_nothing", lambda: refusals(enabled, apps, twins))

            subprocess.run(["/usr/bin/open", "-g", apps["Decoy"]], check=True, timeout=30)
            wait_for(lambda: bool(pids_running(executable_of(apps["Decoy"]))), "decoy start")
            decoy_pid = pids_running(executable_of(apps["Decoy"]))[0]
            wait_for(lambda: bool(window_rows(decoy_pid)), "decoy window")
            # Activate the decoy so a frontmost fallback would pick it.
            subprocess.run(["/usr/bin/open", apps["Decoy"]], check=True, timeout=30)
            wait_for(lambda: sample()["front"] == decoy_pid, "decoy frontmost", 5)

            # Screen Recording alone allows the window AppShot; pressing a
            # control through its snapshot also needs Accessibility.
            capture = "screen_capture" in state["grants"]
            report.check(
                "launch_cold_window",
                lambda: cold(enabled, apps["Window"], decoy_pid, capture, state),
            )
            blocked = sorted({"screen_capture", "accessibility"} - set(state["grants"]))
            if not blocked and "window_appshot" not in state:
                blocked.append("cold launch did not verify a destination AppShot")
            report.check(
                "launch_targeted_action",
                lambda: targeted_action(enabled, state),
                ", ".join(blocked),
            )
            report.check(
                "launch_warm_reuse",
                lambda: warm(enabled, apps["Window"], state, capture, decoy_pid),
            )
            report.check(
                "launch_no_window", lambda: no_window(enabled, apps["NoWindow"], decoy_pid)
            )
            set_opt_in(False)
            report.check("launch_live_opt_out", lambda: live_opt_out(enabled, apps["Late"]))
            if "action" in state:
                # The no-window wait gives a delayed duplicate time to arrive.
                state["action"]["settled_count"] = (CONTROL / "Window.state").read_text()
                assert state["action"]["settled_count"] == "1"
                assert not (CONTROL / "Decoy.state").exists()
    finally:
        save("state", state)
        save("launches", launches())
        set_opt_in(None)
        for app in [*apps.values(), *twins]:
            for pid in pids_running(executable_of(app)):
                os.kill(pid, 15)
            subprocess.run([LSREGISTER, "-u", app], check=False, timeout=30)


def executable_of(app: Path) -> Path:
    return app / "Contents/MacOS" / app.stem


def withdrawn(live: Session, apps: dict[str, Path]) -> None:
    assert "desktop_launch_app" not in live.tools, sorted(live.tools)
    error, result = live.launch(PREFIX + "Window")
    assert error and result.get("code") == "MacosAppLaunchDisabled", result
    assert not launches() and not pids_running(executable_of(apps["Window"]))


def bundle_only(live: Session) -> None:
    schema = live.tools["desktop_launch_app"]["inputSchema"]
    assert set(schema["properties"]) == {"bundle_id"}, schema
    assert schema["required"] == ["bundle_id"] and schema["additionalProperties"] is False


def refusals(live: Session, apps: dict[str, Path], twins: list[Path]) -> None:
    for arguments in (
        {"command": "/usr/bin/open", "args": ["-a", "TextEdit"]},
        {"bundle_id": PREFIX + "Window", "args": ["--new"]},
        {"bundle_id": str(apps["Window"])},
        {"bundle_id": "org.sky-cua.qa.*"},
    ):
        error, result = live.call("desktop_launch_app", arguments)
        assert error, (arguments, result)
    error, result = live.launch(PREFIX + "Missing")
    assert error and result.get("code") == "ApplicationNotFound", result
    error, result = live.launch(PREFIX + "Twin")
    assert error and result.get("code") == "ApplicationAmbiguous", result
    assert not launches(), launches()
    for app in [*apps.values(), *twins]:
        assert not pids_running(executable_of(app)), app
    for twin in twins:
        assert not launches(twin.parent), twin


def cold(live: Session, app: Path, decoy: int, capture: bool, state: Payload) -> None:
    before = sample()
    error, result = live.launch(PREFIX + "Window")
    after = sample()
    assert not error, result
    pid = result["pid"]
    running = pids_running(executable_of(app))
    rows = window_rows(pid)
    state["cold"] = {
        "pid": pid,
        "running": running,
        "launches": launches(),
        "windows": rows,
        "front_before": before["front"],
        "front_after": after["front"],
        "front_after_executable": Path(executable(after["front"])).name,
        "frontmost": result.get("frontmost"),
        "reason": reason(result),
    }
    assert running == [pid], state["cold"]
    assert [entry["pid"] for entry in launches() if entry["role"] == "Window"] == [pid]
    assert result["reused_running_instance"] is False
    assert len(rows) == 1, rows
    # This fixture never activates itself. A system alert taking focus must
    # fail this check too, even if the launched app stayed in the background.
    assert before["front"] == decoy and after["front"] == decoy, state["cold"]
    assert result.get("frontmost") in (None, False), state["cold"]
    shot = result.get("destination_appshot")
    if capture:
        assert shot, result
        assert str(shot["window_id"]) == str(rows[0]["id"]), (shot["window_id"], rows)
        assert shot["app_id"] == PREFIX + "Window", shot["app_id"]
        assert shot["window_id"] not in {str(w["id"]) for w in window_rows(decoy)}
        state["window_appshot"] = shot
    else:
        # Denied grants keep the launch and say why no destination was attached.
        assert shot is None and reason(result) == "capture_failed", result


def targeted_action(live: Session, state: Payload) -> None:
    shot = state["window_appshot"]
    elements = shot["semantic_projection"]["elements"]
    button = next(
        e for e in elements if e.get("role") == "button" and (e.get("name") or "") == "Increment"
    )
    error, result = live.call(
        "desktop_action",
        {
            "operation": "activate",
            "appshot_id": shot["appshot_id"],
            "snapshot_id": shot["action_snapshot"]["snapshot_id"],
            "element_index": button["element_index"],
        },
    )
    assert not error, result
    counter = CONTROL / "Window.state"
    wait_for(lambda: counter.exists() and counter.read_text() == "1", "Increment pressed once")
    state["action"] = {"element": button, "count": counter.read_text()}


def warm(live: Session, app: Path, state: Payload, capture: bool, decoy: int) -> None:
    pid = state["cold"]["pid"]
    # The preceding targeted action has its own activation policy.
    if sample()["front"] != decoy:
        subprocess.run(["/usr/bin/open", CONTROL / "Decoy.app"], check=True, timeout=30)
        wait_for(lambda: sample()["front"] == decoy, "decoy frontmost before warm launch", 5)
    front = sample()["front"]
    assert front == decoy
    error, result = live.launch(PREFIX + "Window")
    assert not error, result
    state["warm"] = {
        "pid": result["pid"],
        "reused": result["reused_running_instance"],
        "running": pids_running(executable_of(app)),
        "front_before": front,
        "front_after": sample()["front"],
        "reason": reason(result),
    }
    assert result["pid"] == pid and result["reused_running_instance"] is True, state["warm"]
    assert state["warm"]["running"] == [pid]
    assert [e["pid"] for e in launches() if e["role"] == "Window"] == [pid]
    assert state["warm"]["front_after"] == front, state["warm"]
    rows = window_rows(pid)
    assert [row["id"] for row in rows] == [state["cold"]["windows"][0]["id"]], rows
    shot = result.get("destination_appshot")
    if capture:
        assert shot and str(shot["window_id"]) == str(rows[0]["id"])
        assert shot["app_id"] == PREFIX + "Window"
    else:
        assert shot is None and reason(result) == "capture_failed", result


def no_window(live: Session, app: Path, decoy: int) -> None:
    start = time.monotonic()
    error, result = live.launch(PREFIX + "NoWindow")
    elapsed = time.monotonic() - start
    assert not error, result
    pid = result["pid"]
    save("no-window-summary", {"pid": pid, "elapsed": elapsed, "reason": reason(result)})
    assert pids_running(executable_of(app)) == [pid]
    assert [e["pid"] for e in launches() if e["role"] == "NoWindow"] == [pid]
    assert not window_rows(pid)
    assert result.get("destination_appshot") is None, "a decoy window was substituted"
    assert reason(result) == "no_window", result
    assert window_rows(decoy), "decoy disappeared"


def live_opt_out(live: Session, app: Path) -> None:
    # This session advertised the tool before the opt-out; its own per-call
    # policy check refuses before the service is asked.
    assert "desktop_launch_app" in live.tools
    error, result = live.launch(PREFIX + "Late")
    assert error and result.get("code") == "MacosAppLaunchDisabled", result
    time.sleep(1)
    assert not pids_running(executable_of(app))
    assert not [e for e in launches() if e["role"] == "Late"]
