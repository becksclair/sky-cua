"""Verify the extracted desktop archive and the daemon behind its private socket."""

from __future__ import annotations

import ctypes
import hashlib
import json
import os
import re
import select
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
from collections.abc import Iterator
from contextlib import closing, contextmanager
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from _plugin_bundle import (
    DARWIN_APP_METADATA,
    DARWIN_ARM64,
    DARWIN_ID,
    DARWIN_SERVICE,
    RUNTIME_BINARY_BASE_NAMES,
    runtime_binary_path,
    validate_darwin_runtime,
)
from macos_qa.probes import BUILD, EVIDENCE


def executable(pid: int) -> Path:
    path = ctypes.create_string_buffer(4096)
    assert ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, path, len(path)) > 0
    return Path(os.fsdecode(path.value))


def service_pid(endpoint: Path) -> int:
    with socket.socket(socket.AF_UNIX) as connection:
        connection.connect(str(endpoint))
        return connection.getsockopt(0, 2)  # SOL_LOCAL, LOCAL_PEERPID


@contextmanager
def tcc_trace(attribution: Path) -> Iterator[None]:
    with attribution.open("w") as log:
        watcher = subprocess.Popen(
            [
                "/usr/bin/log",
                "stream",
                "--level",
                "debug",
                "--style",
                "compact",
                "--predicate",
                'subsystem == "com.apple.TCC" AND eventMessage BEGINSWITH "AUTHREQ_"',
            ],
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    try:
        time.sleep(1)
        assert watcher.poll() is None
        yield
    finally:
        watcher.send_signal(signal.SIGINT)
        watcher.wait(timeout=5)


def verify_preflights(trace: str, pid: int, identifier: str) -> None:
    # TCC logs the subject separately. A child process can have the correct
    # executable path and still use its launching application's grants.
    seen = set()
    for request, service, preflight in re.findall(
        rf"AUTHREQ_CTX: msgID=({pid}\.\d+), .*?service=kTCCService(Accessibility|ScreenCapture|PostEvent), preflight=(\w+)",
        trace,
    ):
        assert preflight == "yes", f"{service} requested consent on read"
        assert f"AUTHREQ_SUBJECT: msgID={request}, subject={identifier}," in trace, (
            request,
            service,
        )
        seen.add(service)
    assert seen == {"Accessibility", "ScreenCapture", "PostEvent"}, (pid, seen)


def verify_denied(report: dict[str, Any], identifier: str) -> None:
    checks = {item["name"]: item for item in report["checks"]}
    for permission, capability in (
        ("accessibility_permission", "can_build_accessibility_tree"),
        ("screen_capture_permission", "can_capture_screen"),
        ("post_event_permission", "can_send_input"),
    ):
        assert identifier in checks[permission]["detail"], checks[permission]
        assert not checks[permission]["ok"] and not report["readiness"][capability]
    assert identifier in report["readiness"]["recommended_next_step"]


def verify_node(install: Path, launcher: Path) -> None:
    with tempfile.TemporaryDirectory(dir="/tmp") as work:
        env = {"HOME": work, "TMPDIR": work, "PATH": "/usr/bin:/bin", "XDG_CACHE_HOME": work}
        node = install / "bin/node"
        assert launcher.resolve() == install / "bin/node_repl"
        identity = subprocess.check_output(
            [
                node,
                "-p",
                "JSON.stringify([process.platform,process.arch,process.version,process.versions.modules,process.execPath])",
            ],
            cwd=work,
            env=env,
            text=True,
            timeout=15,
        )
        assert json.loads(identity) == ["darwin", "arm64", "v26.15.0", "147", str(node)], identity

        # The REPL uses newline-delimited JSON-RPC, unlike the desktop client's framing.
        code = """
            const {createCanvas} = await import('@napi-rs/canvas');
            const {default: sharp} = await import('sharp');
            const image = createCanvas(3, 2).toBuffer('image/png');
            const info = await sharp(image).metadata();
            nodeRepl.write(JSON.stringify([info.format, info.width, info.height, sharp.versions.vips]));
        """
        with subprocess.Popen(
            [launcher], cwd=work, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        ) as proc:
            assert proc.stdin and proc.stdout
            requests = [
                {
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": {"name": "sky-qa", "version": "1"},
                    },
                },
                {"method": "notifications/initialized", "params": {}},
                {
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "js",
                        "arguments": {"title": "Load installed native packages", "code": code},
                    },
                },
            ]
            try:
                for request in requests:
                    print(json.dumps({"jsonrpc": "2.0", **request}), file=proc.stdin, flush=True)
                    if "id" not in request:
                        continue
                    index = request["id"]
                    assert select.select([proc.stdout], [], [], 30)[0], (
                        "node_repl response timed out"
                    )
                    reply = json.loads(proc.stdout.readline())
                    assert reply["id"] == index and "result" in reply, reply
                    result = reply["result"]
                    if index == 1:
                        assert result["serverInfo"]["name"] == "node_repl"
                        assert executable(proc.pid) == node
                    else:
                        assert not result["isError"], result
                        assert json.loads(result["content"][0]["text"]) == [
                            "png",
                            3,
                            2,
                            "8.18.8",
                        ], result
                proc.stdin.close()
                assert proc.wait(timeout=10) == 0
            finally:
                if proc.poll() is None:
                    proc.kill()
        print(
            "Installed darwin-arm64 Node 26.15.0 ABI 147: MCP Canvas PNG decoded by sharp",
            flush=True,
        )


def verify_package() -> None:
    with tempfile.TemporaryDirectory(dir="/tmp") as work:
        root = Path(work).resolve()
        home = root / "home"
        endpoint = root / "service.sock"
        env = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(home),
            "TMPDIR": str(root),
            "XDG_RUNTIME_DIR": str(root),
            "SKY_CUA_SERVICE_SOCKET_PATH": str(endpoint),
            "SKY_CUA_PHONE_DIRECT": "0",
            "SKY_CUA_SURFACES": "desktop",
        }
        package = f"sky-cua-{DARWIN_ARM64}"
        with tarfile.open(BUILD / f"{package}.tar.gz") as archive:
            archive.extractall(root, filter="data")
        payload = root / package
        install = home / ".local/share/sky-cua"
        runtime = install / "bin/runtimes" / DARWIN_ARM64
        launcher = home / ".local/bin/sky-cua-client"
        manifest = json.loads((payload / "RELEASE.json").read_text())
        assert not endpoint.exists() and manifest["target"] == DARWIN_ARM64
        identifier = DARWIN_ID + ".local"
        missing = subprocess.run(
            [payload / "bin/sky-cua-client", "doctor"],
            cwd=root,
            env={**env, "SKY_CUA_SERVICE_PATH": str(root / DARWIN_SERVICE)},
            capture_output=True,
            timeout=30,
        )
        assert missing.returncode and b"reinstall Sky CUA Service" in missing.stderr, missing.stderr
        pids: list[int] = []
        attribution = root / "attribution.log"
        try:
            with tcc_trace(attribution):
                for attempt in ("install", "reinstall"):
                    installer = [sys.executable, "-B", payload / "install.py", "install"]
                    if attempt == "reinstall":
                        # Corrupt only staging. The original process and installed seal must survive.
                        plist = payload / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP_METADATA[0]
                        original = plist.read_bytes()
                        plist.write_bytes(original + b"\n")
                        rejected = subprocess.run(
                            installer, cwd=root, env=env, capture_output=True, timeout=30
                        )
                        assert rejected.returncode and b"codesign" in rejected.stderr
                        assert service_pid(endpoint) == pids[0]
                        validate_darwin_runtime(runtime)
                        plist.write_bytes(original)
                    subprocess.run(installer, cwd=root, env=env, check=True, timeout=30)
                    verify_node(install, launcher.parent / "node_repl")
                    assert not (install / "target").exists()
                    validate_darwin_runtime(runtime)
                    for name in RUNTIME_BINARY_BASE_NAMES:
                        assert (launcher.parent / name).resolve() == install / "bin" / name
                        relative = runtime_binary_path(DARWIN_ARM64, name)
                        with (install / relative).open("rb") as binary:
                            digest = hashlib.file_digest(binary, "sha256").hexdigest()
                        assert digest == manifest["sha256"][str(relative)]
                    cli_pid = None
                    if attempt == "reinstall":
                        # Reverse who starts and who reuses the service.
                        subprocess.check_output([launcher, "health"], cwd=root, env=env, timeout=30)
                        cli_pid = service_pid(endpoint)
                        assert cli_pid != pids[0]
                    # The MCP helper otherwise infers the smoke harness checkout.
                    with closing(
                        McpClient(
                            [str(launcher), "mcp"],
                            cwd=root,
                            base_env={**env, "SKY_CUA_REPO_ROOT": str(install)},
                            gate_deploy=False,
                        )
                    ) as client:
                        client.initialize()
                        assert executable(client.proc.pid) == runtime / "sky-cua-client"
                        assert any(tool["name"] == "doctor" for tool in client.tools_list())
                        pid = service_pid(endpoint)
                        assert executable(pid) == runtime / DARWIN_SERVICE
                        assert cli_pid is None or pid == cli_pid
                        mcp_report = client.tools_call(3, "doctor", {})["structuredContent"][
                            "result"
                        ]
                        cli_report = json.loads(
                            subprocess.check_output(
                                [launcher.parent / "sky-cua-service", "doctor"],
                                cwd=root,
                                env=env,
                                timeout=30,
                            )
                        )
                        verify_denied(mcp_report, identifier)
                        verify_denied(cli_report, identifier)
                        assert cli_report["readiness"] == mcp_report["readiness"]
                        reply = json.loads(
                            subprocess.check_output(
                                [launcher, "health"], cwd=root, env=env, timeout=30
                            )
                        )
                        assert reply["ok"] and reply["service_socket"] == str(endpoint)
                        assert service_pid(endpoint) == pid and pid not in pids
                        pids.append(pid)
                        print(
                            f"{attempt}: client {client.proc.pid}, socket peer {pid}, verified {runtime}",
                            flush=True,
                        )
            chains = attribution.read_text()
            for peer in pids:
                verify_preflights(chains, peer, identifier)
            print(f"TCC preflight subject: {identifier} for {pids}", flush=True)
            (EVIDENCE / "packaging.json").write_text(
                json.dumps(
                    {
                        "service_pids": pids,
                        "tcc_subject": identifier,
                        "sha256": manifest["sha256"],
                    }
                )
            )
        finally:
            if endpoint.is_socket():
                pid = service_pid(endpoint)
                if executable(pid) == runtime / DARWIN_SERVICE:
                    os.kill(pid, signal.SIGTERM)
