"""Upgrade an isolated Apple Silicon REPL and exercise both registrations in Codex."""

from __future__ import annotations

import hashlib
import json
import plistlib
import subprocess
import sys
import tarfile
import time
from collections.abc import Iterator
from contextlib import closing, contextmanager
from pathlib import Path
from typing import Any

from _codex_app_server import CodexAppServerClient
from _plugin_bundle import DARWIN_APP_METADATA, DARWIN_ARM64, DARWIN_ID, validate_darwin_runtime
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    RUNTIME,
    SERVICE,
    environment,
    pids_running,
    restart_service,
    service_pid,
    window_rows,
)
from macos_qa.cua import readback
from macos_qa.packaging import executable, reject_damaged_upgrade, verify_denied
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    bring_forward,
    fixture,
    let_sharing_notice_pass,
)

Payload = dict[str, Any]


def seed_repl(root: Path) -> None:
    root.mkdir(parents=True)
    with tarfile.open(BUILD / "node-only.tar.gz") as archive:
        archive.extractall(root, filter="data")
    assert not (root / "RELEASE.json").exists() and not (root / "bin/sky-cua-client").exists()
    assert json.loads((root / "manifest.json").read_bytes())["source"]["producer_commit"] == (
        "18d7115a9932a95c67edfe49e5fea2a4c7b5af6a"
    )


class Host:
    def __init__(self, client: CodexAppServerClient) -> None:
        self.client = client
        client.initialize(
            client_name="sky-qa", client_version="1", capabilities={"experimentalApi": True}
        )
        self.thread = client.request("thread/start", {"cwd": str(RUNTIME), "ephemeral": True})[
            "thread"
        ]["id"]
        status = client.request("mcpServerStatus/list", {"threadId": self.thread, "limit": 100})
        assert not status.get("nextCursor")
        self.tools = {row["name"]: set(row["tools"]) for row in status["data"]}
        assert len(self.tools) == len(status["data"])
        assert self.tools["node_repl"] == {"js", "js_reset", "js_add_node_module_dir"}

    def discover(self) -> None:
        assert set(self.tools) == {"node_repl", "computer-use"}
        assert {"doctor", "observe", "desktop_keyboard", "desktop_pointer"} <= self.tools[
            "computer-use"
        ]
        result = self.client.request("skills/list", {"cwds": [str(RUNTIME)], "forceReload": True})
        skills = result["data"][0]["skills"]
        for name in ("computer-use", "browser-use"):
            (skill,) = [s for s in skills if s["name"] == name and s["enabled"]]
            assert Path(skill["path"]).resolve() == INSTALL / "skills" / name / "SKILL.md"
            if name == "computer-use":
                assert "macOS" in skill["description"]
        assert pids_running(INSTALL / "bin/node")
        assert pids_running(INSTALL / "bin/runtimes" / DARWIN_ARM64 / "sky-cua-client")
        print(
            "PASS fresh Codex thread, two installed servers, effective tools and skills", flush=True
        )

    def call(self, tool: str, **args: Any) -> Payload:
        return self.client.request(
            "mcpServer/tool/call",
            {
                "server": "node_repl" if tool == "js" else "computer-use",
                "threadId": self.thread,
                "tool": tool,
                "arguments": args,
            },
        )

    def js(self, code: str) -> Any:
        result = self.call("js", title="Verify installed desktop", code=code)
        assert not result.get("isError"), "installed REPL failed"
        return json.loads(result["content"][0]["text"])


@contextmanager
def host() -> Iterator[Host]:
    env = environment()
    del env["SKY_CUA_REPO_ROOT"]
    env["CODEX_HOME"] = str(CONTROL / "codex")
    with closing(
        CodexAppServerClient([str(BUILD / "bin/codex"), "app-server"], cwd=RUNTIME, env=env)
    ) as client:
        yield Host(client)


def registration(name: str, command: str, args: list[str]) -> str:
    # Forward just the private guest socket and test policy to both subprocesses.
    return (
        f"[mcp_servers.{name}]\ncommand = {json.dumps(str(INSTALL / 'bin' / command))}\n"
        f"args = {json.dumps(args)}\n"
        'env_vars = ["SKY_CUA_SERVICE_SOCKET_PATH", "SKY_CUA_PHONE_DIRECT", "SKY_CUA_SURFACES", "XDG_RUNTIME_DIR"]\n'
    )


def exercise(client: Host, denied: bool) -> None:
    doctor = grouped_structured_result(client.call("doctor"))
    peer = service_pid()
    assert executable(peer) == SERVICE
    if denied:
        identifier = plistlib.loads(
            (INSTALL / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP_METADATA[0]).read_bytes()
        )["CFBundleIdentifier"]
        assert identifier in (DARWIN_ID, DARWIN_ID + ".local"), identifier
        verify_denied(doctor, identifier)
    else:
        for key in ("can_build_accessibility_tree", "can_capture_screen", "can_send_input"):
            assert doctor["readiness"][key], key
    with fixture("Repl") as pid:
        bring_forward("Repl", pid)
        # Creation records also identify the target when macOS redacts window titles.
        rows = [
            json.loads(line)
            for line in (EVIDENCE / "Repl.log").read_text().splitlines()
            if '"created"' in line
        ]
        windows = {r["created"]: r["window"] for r in rows}
        assert set(windows) == {"Repl", "Sibling"}
        assert set(windows.values()) == {w["id"] for w in window_rows(pid)}
        window = str(windows["Repl"])
        readback(0)
        if not denied:
            client.call("observe", surface="desktop", window_id=window)
            let_sharing_notice_pass()
            bring_forward("Repl", pid)
        observed = client.call("observe", surface="desktop", window_id=window)
        if denied:
            assert observed.get("isError") and "PermissionRequired" in json.dumps(observed)
        else:
            shot = grouped_structured_result(observed)
            assert shot["window_id"] == window and shot["image"]["sha256"]
            result = client.call(
                "desktop_keyboard", operation="press_key", key="k", **appshot_action_fences(shot)
            )
            assert not result.get("isError")
        time.sleep(0.5)
        readback(0 if denied else 1)
        assert service_pid() == peer
        target = json.dumps({"pid": pid, "window_id": window})
        answer = client.js(
            "const {sky}=await import('@heliasar/sky-cua');"
            f"const target={target};"
            "const shot=await sky.get_app_state({request_id:'upgrade',target}).catch(e=>e.code);"
            "nodeRepl.write(JSON.stringify(typeof shot==='string'?shot:[shot.observation.window_id,shot.image.dimensions.width]));"
        )
        if denied:
            assert answer == "PermissionRequired"
        else:
            assert answer[0] == window and answer[1] > 0
            assert (
                client.js(
                    "nodeRepl.write(JSON.stringify((await sky.press_key({observation:shot.observation,key:'k'})).success));"
                )
                is True
            )
        time.sleep(0.5)
        readback(0 if denied else 2)
        assert service_pid() == peer and executable(peer) == SERVICE
        print(
            f"PASS service peer {peer}, window {window}, sibling unchanged, "
            + ("both captures denied" if denied else "two captures and counts 0 -> 1 -> 2"),
            flush=True,
        )


def run_upgrade(denied: bool) -> None:
    restart_service()
    config = CONTROL / "codex/config.toml"
    config.parent.mkdir()
    node = "[features]\nplugins = false\n" + registration("node_repl", "node_repl", [])
    config.write_text(node)
    package = f"sky-cua-{DARWIN_ARM64}"
    payload = CONTROL / package
    with tarfile.open(BUILD / f"{package}.tar.gz") as archive:
        archive.extractall(CONTROL, filter="data")
    repl = LAUNCHER.parent / "node_repl"
    phone = INSTALL / "skills/phone-use/SKILL.md"
    if denied:
        if INSTALL.exists():
            # Only repeat over this fixture's own prior install, before consent.
            assert phone.read_text() == "prior skill" and repl.is_symlink()
            INSTALL.rename(CONTROL / "previous")
            repl.unlink()
        seed_repl(INSTALL)
        LAUNCHER.parent.mkdir(parents=True, exist_ok=True)
        repl.symlink_to(INSTALL / "bin/node_repl")
        for name in ("computer-use", "browser-use", "phone-use"):
            folder = INSTALL / "skills" / name
            folder.mkdir(parents=True)
            (folder / "SKILL.md").write_text("prior skill")
        reject_damaged_upgrade(payload, environment())
        assert not (INSTALL / "RELEASE.json").exists() and config.read_text() == node
        with host() as legacy:
            assert set(legacy.tools) == {"node_repl"}
            assert legacy.js(
                "const {sky}=await import('@heliasar/sky-cua');"
                "nodeRepl.write(JSON.stringify([6*7,await sky.list_apps().then(()=>true,e=>e.code)]));"
            ) == [42, "SKY_CUA_TARGET_UNAVAILABLE"]
            print("PASS #112 arithmetic works, Darwin placeholder rejects list_apps", flush=True)
        subprocess.run(
            [sys.executable, "-B", payload / "install.py", "install"],
            cwd=CONTROL,
            env=environment(),
            check=True,
            timeout=60,
        )
    assert (INSTALL / "RELEASE.json").read_bytes() == (payload / "RELEASE.json").read_bytes()
    assert config.read_text() == node
    assert phone.read_text() == "prior skill"
    assert repl.resolve() == INSTALL / "bin/node_repl"
    validate_darwin_runtime(INSTALL / "bin/runtimes" / DARWIN_ARM64)
    manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
    digest = hashlib.sha256(SERVICE.read_bytes()).hexdigest()
    assert digest == manifest["sha256"][str(SERVICE.relative_to(INSTALL))]
    print("Verified installed service", SERVICE, digest, flush=True)
    config.write_text(node + registration("computer-use", "sky-cua-client", ["mcp"]))
    try:
        with host() as first:
            first.discover()
            assert first.js("nodeRepl.write(6*7)") == 42
        with host() as restarted:
            restarted.discover()
            exercise(restarted, denied)
    finally:
        restart_service()
