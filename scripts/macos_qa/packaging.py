"""Verify the extracted desktop archive and the daemon behind its private socket."""

from __future__ import annotations

import ctypes
import hashlib
import json
import os
import plistlib
import re
import select
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
from collections.abc import Callable, Iterator
from contextlib import closing, contextmanager
from pathlib import Path
from typing import Any, Protocol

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
from macos_qa.probes import BUILD, EVIDENCE, wait_for


def record_archive() -> None:
    package = f"sky-cua-{DARWIN_ARM64}"
    path = BUILD / f"{package}.tar.gz"
    with path.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    with tarfile.open(path) as archive:
        stream = archive.extractfile(f"{package}/share/provenance/SKY_CUA_BUILD_ATTESTATION.json")
        assert stream
        attestation = json.load(stream)
    record = {
        "sha256": digest,
        "producer_commit": attestation["producer_commit"],
        "release_eligible": attestation["release_eligible"],
    }
    (EVIDENCE / "archive.json").write_text(json.dumps(record))
    print("Darwin archive", record, flush=True)


def executable(pid: int) -> Path:
    path = ctypes.create_string_buffer(4096)
    assert ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, path, len(path)) > 0
    return Path(os.fsdecode(path.value))


def service_pid(endpoint: Path) -> int:
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(3)
        connection.connect(str(endpoint))
        return connection.getsockopt(0, 2)  # SOL_LOCAL, LOCAL_PEERPID


def lifecycle(event: str, pid: int, **fields: Any) -> None:
    with (EVIDENCE / "shutdown.jsonl").open("a") as stream:
        print(
            json.dumps({"time": time.monotonic(), "event": event, "pid": pid, **fields}),
            file=stream,
        )


class QuitTimeout(TimeoutError):
    """The verified service or its socket outlived a normal quit."""


def quit_service(endpoint: Path, service: Path, pid: int, *, timeout: float = 12) -> None:
    """One normal quit. Never signal a replacement or escalate a timeout."""
    assert pid > 1 and service_pid(endpoint) == pid and executable(pid) == service
    lifecycle("SIGTERM", pid)
    os.kill(pid, signal.SIGTERM)
    wait_for_exit(endpoint, pid, timeout)


def cleanup_service(endpoint: Path, service: Path) -> None:
    """Preserve the original failure, and never retry a timed-out quit."""
    failure = sys.exception()
    if isinstance(failure, QuitTimeout) or not endpoint.is_socket():
        return
    try:
        peer = service_pid(endpoint)
        if executable(peer) == service:
            quit_service(endpoint, service, peer)
    except Exception as cleanup:
        if failure is None:
            raise
        failure.add_note(f"Service cleanup failed: {cleanup!r}")


def wait_for_exit(endpoint: Path, pid: int, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    exited = released = False
    while True:
        if not released and not endpoint.exists():
            released = True
            lifecycle("socket_released", pid)
        if not exited:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                exited = True
                lifecycle("exited", pid)
        if exited and released:
            return
        if time.monotonic() >= deadline:
            lifecycle("timeout", pid, exited=exited, released=released)
            raise QuitTimeout(f"service {pid}: exited={exited}, socket released={released}")
        time.sleep(0.02)


def verify_stalled_quit(endpoint: Path, service: Path, pid: int) -> None:
    """Queue an identity connection and SIGTERM together on the private test service."""
    assert pid > 1 and service_pid(endpoint) == pid and executable(pid) == service
    lifecycle("stall", pid)
    os.kill(pid, signal.SIGSTOP)
    try:
        wait_for(
            lambda: (
                "T"
                in subprocess.check_output(
                    ["ps", "-o", "state=", "-p", str(pid)], text=True, timeout=2
                )
            ),
            "service did not stop",
            3,
        )
        try:
            quit_service(endpoint, service, pid, timeout=0.4)
        except QuitTimeout:
            assert endpoint.is_socket() and executable(pid) == service
        else:
            raise AssertionError("stopped service exited")
    finally:
        if executable(pid) == service:
            os.kill(pid, signal.SIGCONT)
            lifecycle("resume", pid)
    # No second SIGTERM. The listener must remember the original request.
    wait_for_exit(endpoint, pid, 12)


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


class Cell(Protocol):
    def __call__(
        self, title: str, code: str, *, cancel_when: Callable[[str], None] | None = None
    ) -> Any: ...


@contextmanager
def installed_repl(
    launcher: Path,
    node: Path,
    cwd: Path,
    env: dict[str, str],
    *,
    payload_size: Callable[[int], None] | None = None,
    on_start: Callable[[subprocess.Popen[str]], None] | None = None,
) -> Iterator[Cell]:
    """Exercise the install's real persistent JS tool over newline-delimited JSON-RPC."""
    with subprocess.Popen(
        [launcher], cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as proc:
        writer, reader = proc.stdin, proc.stdout
        assert writer and reader
        index = 0

        def request(
            method: str, *, cancel_when: Callable[[str], None] | None = None, **params: Any
        ) -> dict[str, Any]:
            nonlocal index
            index += 1
            message = {"jsonrpc": "2.0", "id": index, "method": method, "params": params}
            encoded = json.dumps(message)
            print(encoded, file=writer, flush=True)
            if cancel_when is not None:
                cancel_when(params["_meta"]["turn_id"])
                print(
                    json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "method": "notifications/cancelled",
                            "params": {"requestId": index},
                        }
                    ),
                    file=writer,
                    flush=True,
                )
            assert select.select([reader], [], [], 40)[0], "node_repl response timed out"
            line = reader.readline()
            if payload_size:
                payload_size(len(encoded) + len(line.rstrip("\n").encode()))
            reply = json.loads(line)
            assert reply["id"] == index and "result" in reply, reply
            return reply["result"]

        def cell(title: str, code: str, *, cancel_when: Callable[[str], None] | None = None) -> Any:
            result = request(
                "tools/call",
                cancel_when=cancel_when,
                name="js",
                arguments={"title": title, "code": code},
                _meta={"session_id": "guest-repl", "turn_id": f"turn-{index}"},
            )
            if cancel_when is not None:
                assert (
                    result["isError"] and "js execution cancelled" in result["content"][0]["text"]
                ), result
                return None
            assert not result["isError"], result
            return json.loads(result["content"][0]["text"])

        try:
            server = request(
                "initialize",
                protocolVersion="2025-11-25",
                capabilities={},
                clientInfo={"name": "sky-qa", "version": "1"},
            )
            assert server["serverInfo"]["name"] == "node_repl"
            assert executable(proc.pid) == node
            print(
                json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}),
                file=writer,
                flush=True,
            )
            if on_start:
                on_start(proc)
            yield cell
            writer.close()
            assert proc.wait(timeout=10) == 0
        finally:
            if proc.poll() is None:
                proc.kill()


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

        code = """
            const {createCanvas} = await import('@napi-rs/canvas');
            const {default: sharp} = await import('sharp');
            const image = createCanvas(3, 2).toBuffer('image/png');
            const info = await sharp(image).metadata();
            nodeRepl.write(JSON.stringify([info.format, info.width, info.height, sharp.versions.vips]));
        """
        with installed_repl(launcher, node, Path(work), env) as cell:
            assert cell("Load installed native packages", code) == ["png", 3, 2, "8.18.8"]
        print(
            "Installed darwin-arm64 Node 26.15.0 ABI 147: MCP Canvas PNG decoded by sharp",
            flush=True,
        )


def reject_damaged_upgrade(payload: Path, env: dict[str, str]) -> None:
    plist = payload / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP_METADATA[0]
    original = plist.read_bytes()
    try:
        plist.write_bytes(original + b"\n")
        rejected = subprocess.run(
            [sys.executable, "-B", payload / "install.py", "install"],
            cwd=payload.parent,
            env=env,
            capture_output=True,
            timeout=30,
        )
        assert rejected.returncode and b"codesign" in rejected.stderr
    finally:
        plist.write_bytes(original)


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
        identifier = plistlib.loads(
            (payload / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP_METADATA[0]).read_bytes()
        )["CFBundleIdentifier"]
        assert identifier in (DARWIN_ID, DARWIN_ID + ".local"), identifier
        missing = subprocess.run(
            [payload / "bin/sky-cua-client", "doctor"],
            cwd=root,
            env={**env, "SKY_CUA_SERVICE_PATH": str(root / DARWIN_SERVICE)},
            capture_output=True,
            timeout=30,
        )
        assert missing.returncode and b"reinstall Sky CUA Service" in missing.stderr, missing.stderr
        pids: list[int] = []
        service = runtime / DARWIN_SERVICE
        attribution = root / "attribution.log"
        try:
            with tcc_trace(attribution):
                for attempt in ("install", "reinstall"):
                    installer = [sys.executable, "-B", payload / "install.py", "install"]
                    if attempt == "reinstall":
                        reject_damaged_upgrade(payload, env)
                        assert service_pid(endpoint) == pids[0]
                        validate_darwin_runtime(runtime)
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
                        assert executable(pid) == service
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
            verify_stalled_quit(endpoint, service, pids[-1])
            report = json.loads(
                subprocess.check_output([launcher, "doctor"], cwd=root, env=env, timeout=30)
            )
            verify_denied(report, identifier)
            successor = service_pid(endpoint)
            assert successor not in pids and executable(successor) == service
            lifecycle("doctor", successor, grants=[])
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
            cleanup_service(endpoint, service)
