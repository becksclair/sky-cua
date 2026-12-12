"""Verify the extracted desktop archive and the daemon behind its private socket."""

from __future__ import annotations

import ctypes
import hashlib
import json
import os
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
from contextlib import closing
from pathlib import Path

from _mcp_stdio import McpClient
from _plugin_bundle import DARWIN_ARM64, RUNTIME_BINARY_BASE_NAMES, validate_darwin_runtime
from macos_qa.probes import BUILD, EVIDENCE


def executable(pid: int) -> Path:
    path = ctypes.create_string_buffer(4096)
    assert ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, path, len(path)) > 0
    return Path(os.fsdecode(path.value))


def service_pid(endpoint: Path) -> int:
    with socket.socket(socket.AF_UNIX) as connection:
        connection.connect(str(endpoint))
        return connection.getsockopt(0, 2)  # SOL_LOCAL, LOCAL_PEERPID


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
        pids = []
        try:
            for attempt in ("install", "reinstall"):
                if attempt == "reinstall":
                    assert service_pid(endpoint) == pids[0]
                subprocess.run(
                    [sys.executable, "-B", payload / "install.py", "install"],
                    cwd=root,
                    env=env,
                    check=True,
                    timeout=30,
                )
                assert not (install / "target").exists()
                validate_darwin_runtime(runtime)
                for name in RUNTIME_BINARY_BASE_NAMES:
                    assert (launcher.parent / name).resolve() == install / "bin" / name
                    with (runtime / name).open("rb") as binary:
                        digest = hashlib.file_digest(binary, "sha256").hexdigest()
                    assert digest == manifest["sha256"][str((runtime / name).relative_to(install))]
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
                    assert executable(pid) == runtime / "sky-cua-service"
                    reply = json.loads(
                        subprocess.check_output([launcher, "health"], cwd=root, env=env, timeout=30)
                    )
                    assert reply["ok"] and reply["service_socket"] == str(endpoint)
                    assert service_pid(endpoint) == pid and pid not in pids
                    pids.append(pid)
                    print(
                        f"{attempt}: client {client.proc.pid}, socket peer {pid}, verified {runtime}",
                        flush=True,
                    )
            (EVIDENCE / "packaging.json").write_text(
                json.dumps({"service_pids": pids, "sha256": manifest["sha256"]})
            )
        finally:
            if endpoint.is_socket():
                pid = service_pid(endpoint)
                if executable(pid) == runtime / "sky-cua-service":
                    os.kill(pid, signal.SIGTERM)
