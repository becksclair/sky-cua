"""Browser control-plane fixtures for hermetic service tests and the Browse guest."""

from __future__ import annotations

import json
import os
import shutil
import socket
import stat
import struct
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import AbstractContextManager, ExitStack, suppress
from pathlib import Path
from types import TracebackType
from typing import Any, BinaryIO, Self, cast
from uuid import uuid4

JsonObject = dict[str, Any]

# Any caller can wait behind the other owners on the Browse queue.
_BROWSER_SOCKET_TIMEOUT = 20.0


def debug_service_binary(repo_root: Path) -> Path:
    """Return the debug binary path; callers decide whether absence is a skip."""
    return repo_root / "target" / "debug" / "sky-cua-service"


def _write_frame(stream: socket.socket, payload: JsonObject) -> None:
    body = json.dumps(payload, separators=(",", ":")).encode()
    stream.sendall(struct.pack("=I", len(body)) + body)


def _read_exact(stream: socket.socket, length: int) -> bytes:
    chunks: list[bytes] = []
    remaining = length
    while remaining:
        chunk = stream.recv(remaining)
        if not chunk:
            raise EOFError("socket closed while reading frame")
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks)


def _read_frame(stream: socket.socket) -> JsonObject:
    size = struct.unpack("=I", _read_exact(stream, 4))[0]
    value = json.loads(_read_exact(stream, size))
    if not isinstance(value, dict):
        raise TypeError(f"expected JSON object frame, got {value!r}")
    return cast(JsonObject, value)


class Transcript:
    """Thread-safe JSONL evidence recorder."""

    def __init__(self, path: Path | None) -> None:
        self.path = path
        self._lock = threading.Lock()

    def append(self, lane: str, direction: str, message: JsonObject) -> None:
        if self.path is None:
            return
        record = {
            "monotonic_ns": time.monotonic_ns(),
            "lane": lane,
            "direction": direction,
            "message": message,
        }
        with self._lock, self.path.open("a", encoding="utf-8") as output:
            output.write(json.dumps(record, sort_keys=True) + "\n")


class ServiceClient(AbstractContextManager["ServiceClient"]):
    """Persistent ordinary service IPC client."""

    def __init__(self, socket_path: Path, transcript: Transcript, name: str) -> None:
        self.name = name
        self.transcript = transcript
        self._socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._socket.settimeout(_BROWSER_SOCKET_TIMEOUT)
        self._socket.connect(str(socket_path))
        self._file = self._socket.makefile("rwb", buffering=0)
        self._lock = threading.Lock()

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.close()

    def call(self, request: JsonObject) -> JsonObject:
        with self._lock:
            self.transcript.append(self.name, "sent", request)
            self._file.write(json.dumps(request, separators=(",", ":")).encode() + b"\n")
            line = self._file.readline()
            if not line:
                raise EOFError(f"ordinary service client {self.name} disconnected")
            response = json.loads(line)
            if not isinstance(response, dict):
                raise TypeError(f"unexpected service response: {response!r}")
            value = cast(JsonObject, response)
            self.transcript.append(self.name, "received", value)
            return value

    def close(self) -> None:
        self._file.close()
        self._socket.close()


class RawCodexClient(AbstractContextManager["RawCodexClient"]):
    """Raw upstream Codex Browser compatibility client."""

    def __init__(self, socket_path: Path, transcript: Transcript) -> None:
        self.transcript = transcript
        self._socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._socket.settimeout(_BROWSER_SOCKET_TIMEOUT)
        self._socket.connect(str(socket_path))
        self._next_id = 1

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.close()

    def send_request(self, method: str, params: JsonObject | None = None) -> int:
        request_id = self._next_id
        self._next_id += 1
        message = {
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
            "params": {} if params is None else params,
        }
        self.send(message)
        return request_id

    def send(self, message: JsonObject) -> None:
        self.transcript.append("codex", "sent", message)
        _write_frame(self._socket, message)

    def receive(self) -> JsonObject:
        message = _read_frame(self._socket)
        self.transcript.append("codex", "received", message)
        return message

    def call(self, method: str, params: JsonObject | None = None) -> JsonObject:
        request_id = self.send_request(method, params)
        while True:
            message = self.receive()
            if message.get("id") == request_id:
                return message

    def close(self) -> None:
        self._socket.close()


class BrowserControlHarness(AbstractContextManager["BrowserControlHarness"]):
    """Launch a real debug service against hermetic fake browser endpoints."""

    def __init__(
        self,
        repo_root: Path,
        root: Path,
        *,
        mode: str | None,
    ) -> None:
        self.repo_root = repo_root
        self.root = root
        self.mode = mode
        self.root.mkdir(mode=0o700, parents=True)
        os.chmod(self.root, 0o700)
        requested_runtime = self.root / "runtime"
        self._short_runtime_dir: Path | None = None
        if len(os.fsencode(requested_runtime / "codex-browser.sock")) >= 100:
            self._short_runtime_dir = Path(
                tempfile.mkdtemp(prefix="sky-cua-acceptance-", dir="/tmp")
            )
            self.runtime_dir = self._short_runtime_dir
        else:
            self.runtime_dir = requested_runtime
            self.runtime_dir.mkdir(mode=0o700)
        os.chmod(self.runtime_dir, 0o700)
        self.artifact_dir = self.root / "artifacts"
        self.artifact_dir.mkdir(mode=0o700)
        self.state_home = self.root / "state"
        self.state_home.mkdir(mode=0o700)
        self.journal_path = self.state_home / "sky-cua" / "browser-control-recovery-v1.json"
        self.service_socket = self.runtime_dir / "service.sock"
        self.codex_socket = self.runtime_dir / "codex-browser.sock"
        self.stderr_path = self.artifact_dir / "service.stderr.log"
        self.transcript = Transcript(self.artifact_dir / "wire-transcript.jsonl")
        self.process: subprocess.Popen[bytes] | None = None
        self._stderr: BinaryIO | None = None

    def __enter__(self) -> Self:
        binary = self.runtime_dir / "browse"
        shutil.copyfile(
            self.repo_root
            / "crates/sky-cua-browser/src/control_plane/integration/browse/fixture.py",
            binary,
        )
        binary.chmod(0o700)
        (self.runtime_dir / "state").write_text(json.dumps({"relay": "initial", "tabs": []}))
        (self.runtime_dir / "machine-config.toml").write_text(
            '[browser_control]\nbrowse_id = "test"\nbrowse_name = "Fixture"\n'
            f"browse_binary = {json.dumps(str(binary))}\n"
        )
        try:
            self._launch_service()
            self._wait_for_control_plane_ready()
        except BaseException:
            self.close()
            raise
        return self

    def _launch_service(self) -> None:
        binary = debug_service_binary(self.repo_root)
        environment = {
            key: value for key, value in os.environ.items() if not key.startswith("SKY_CUA_")
        }
        if self.mode is not None:
            environment["SKY_CUA_BROWSER_CONTROL_MODE"] = self.mode
        environment.update(
            {
                "SKY_CUA_PHONE_DIRECT": "0",
                "SKY_CUA_SURFACES": "browser",
                "SKY_CUA_SERVICE_SOCKET_PATH": str(self.service_socket),
                "SKY_CUA_CODEX_BROWSER_SOCKET_PATH": str(self.codex_socket),
                "SKY_CUA_CONFIG_PATH": str(self.runtime_dir / "machine-config.toml"),
                "XDG_RUNTIME_DIR": str(self.runtime_dir),
                "XDG_STATE_HOME": str(self.state_home),
                "RUST_LOG": "sky_cua_service=debug,sky_cua_browser=debug",
            }
        )
        self._stderr = self.stderr_path.open("ab")
        self.process = subprocess.Popen(
            [str(binary), "daemon"],
            cwd=self.repo_root,
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=self._stderr,
        )
        self._wait_for_socket(self.service_socket)
        self._wait_for_socket(self.codex_socket)
        self._assert_owner_only(self.service_socket)
        self._assert_owner_only(self.codex_socket)

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.close()

    def ordinary_client(self, name: str) -> ServiceClient:
        return ServiceClient(self.service_socket, self.transcript, name)

    def codex_client(self) -> RawCodexClient:
        return RawCodexClient(self.codex_socket, self.transcript)

    def control_plane_status(self, name: str = "acceptance-status") -> JsonObject:
        """Return the production control-plane snapshot without bridge mutation."""
        with self.ordinary_client(name) as client:
            response = client.call(
                browser_request(
                    "direct_mcp",
                    name,
                    f"{name}-operation",
                    {"type": "status"},
                )
            )
        try:
            return cast(
                JsonObject,
                response["response"]["report"]["control_plane"],
            )
        except (KeyError, TypeError) as error:
            raise AssertionError(f"missing browser control-plane status: {response!r}") from error

    def restart_service(self) -> JsonObject:
        """Restart only the real daemon, preserving browser and persistent state."""
        previous = self.control_plane_status("before-daemon-restart")
        previous_generation = str(previous["daemon_generation"])
        self._terminate_service()
        for path in (self.service_socket, self.codex_socket):
            with suppress(FileNotFoundError):
                path.unlink()
        self._launch_service()
        return self._wait_for_control_plane_ready(
            previous_generation=previous_generation,
        )

    def _wait_for_socket(self, path: Path, timeout: float = 8.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if path.exists() and stat.S_ISSOCK(path.stat().st_mode):
                return
            if self.process is not None and self.process.poll() is not None:
                self._flush_stderr()
                raise RuntimeError(
                    f"sky-cua-service exited with {self.process.returncode}; "
                    f"stderr={self.stderr_path.read_text(errors='replace')}"
                )
            time.sleep(0.02)
        raise TimeoutError(f"sky-cua-service did not create {path}")

    @staticmethod
    def _assert_owner_only(path: Path) -> None:
        assert stat.S_IMODE(path.stat().st_mode) == 0o600

    def _wait_for_control_plane_ready(
        self,
        timeout: float = 8.0,
        *,
        previous_generation: str | None = None,
    ) -> JsonObject:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            snapshot = self.control_plane_status("bootstrap-status")
            generation = str(snapshot["daemon_generation"])
            if generation != previous_generation and snapshot.get("ready") is True:
                return snapshot
            time.sleep(0.02)
        raise TimeoutError("sky-cua Browse adapter did not become ready")

    def _flush_stderr(self) -> None:
        if self._stderr is not None:
            self._stderr.flush()

    def _terminate_service(self) -> None:
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)
        self.process = None
        self._flush_stderr()
        if self._stderr is not None:
            self._stderr.close()
            self._stderr = None

    def close(self) -> None:
        self._terminate_service()
        if self._short_runtime_dir is not None:
            shutil.rmtree(self._short_runtime_dir, ignore_errors=True)
            self._short_runtime_dir = None


def browser_request(
    caller: str,
    connection_id: str,
    operation_id: str,
    request: JsonObject,
    *,
    session_id: str | None = None,
    thread_id: str | None = None,
    turn_id: str | None = None,
) -> JsonObject:
    """Build an exact ordinary service browser request with explicit provenance."""
    logical_session = session_id or f"session-{connection_id}"
    logical: JsonObject = {"session_id": logical_session}
    if thread_id is not None:
        logical["thread_id"] = thread_id
    if turn_id is not None:
        logical["turn_id"] = turn_id
    identity: JsonObject = {"session_id": logical_session, "turn_id": turn_id or "turn-1"}
    if thread_id is not None:
        identity["thread_id"] = thread_id
    return {
        "type": "browser",
        "request": request,
        "identity": identity,
        "context": {
            "provenance": {
                "caller": caller,
                "source": "installer_declaration",
                "connection_id": connection_id,
                "declared_caller": caller,
                "client_info": {"name": caller, "version": "acceptance"},
            },
            "logical_identity": logical,
            "operation_identity": {
                "operation_id": operation_id,
                "request_id_fingerprint": f"fingerprint:{operation_id}",
            },
        },
    }


def selected_browser(report: JsonObject, profile: JsonObject, relay: str) -> JsonObject:
    (target,) = report["available_targets"]
    assert target["available"] and target["target"] == "user_chrome"
    info = json.loads(target["detail"])
    assert info["id"] == "browse:" + profile["id"] and info["type"] == "extension"
    meta = info["metadata"]
    assert meta["provider"] == "browse" and meta["skyCuaBridgeTransport"] == "opencode_browse"
    assert meta["browserInstanceId"] == profile["id"] and meta["profile"] == profile["name"]
    assert meta["relayInstanceId"] == relay and meta["extensionVersion"] == profile["version"]
    return info


def verify_callers(
    service_socket: Path,
    codex_socket: Path,
    origin: str,
    profile: JsonObject,
    relay: str,
    previous: dict[str, str] | None = None,
) -> tuple[str, dict[str, str]]:
    """Use new connections and stable logical owners on each pass. Never log live frames."""
    trace = Transcript(None)
    callers = ("codex_cli", "open_code", "pi")
    urls = {name: f"{origin}/owner/{name}" for name in callers}
    with ExitStack() as stack:
        codex = stack.enter_context(RawCodexClient(codex_socket, trace))
        peers = {
            name: stack.enter_context(ServiceClient(service_socket, trace, str(uuid4())))
            for name in callers[1:]
        }

        def ordinary(name: str, action: str, **args: str) -> JsonObject:
            peer = peers[name]
            return peer.call(
                browser_request(
                    name, peer.name, str(uuid4()), {"type": action, **args}, session_id=f"qa-{name}"
                )
            )

        params = {
            "caller_provenance": "codex_cli",
            "session_id": "qa-codex",
            "turn_id": "acceptance",
        }
        assert codex.call("ping", params)["result"] == "pong"
        info = codex.call("getInfo", params)["result"]
        params["browser_id"] = info["id"]

        def status() -> str:
            report = ordinary("open_code", "status")["response"]["report"]
            assert selected_browser(report, profile, relay) == info
            plane = report["control_plane"]
            assert plane["ready"] and plane["migration_mode"] == "browse"
            connected = {(c["caller"], c["ingress"]) for c in plane["clients"]}
            assert {
                ("codex_cli", "raw_native_pipe"),
                ("pi", "mcp"),
                ("open_code", "mcp"),
            } <= connected
            assert plane["daemon_generation"]
            return str(plane["daemon_generation"])

        pi_report = ordinary("pi", "status")["response"]["report"]
        assert selected_browser(pi_report, profile, relay) == info
        generation = status()
        assert pi_report["control_plane"]["daemon_generation"] == generation
        if previous is None:
            opened = codex.call(
                "createTab", {**params, "type": "create_tab", "url": urls["codex_cli"]}
            )
            tabs = {"codex_cli": opened["result"]["id"]}
            for name in peers:
                reply = ordinary(name, "open", url=urls[name])
                tabs[name] = reply["response"]["response"]["tab"]["tab_id"]
            assert len(set(tabs.values())) == 3
        else:
            tabs = previous

        # Synchronize reads on three independent sockets, then try a foreign mutation
        # from each owner. The scheduler may serialize the Browse operations.
        ready = threading.Barrier(len(callers), timeout=10)

        def check(name: str, other: str) -> None:
            foreign = tabs[other]
            ready.wait()
            if name == "codex_cli":
                (tab,) = codex.call("getTabs", {**params, "type": "list_tabs"})["result"]
                assert (tab["id"], tab["url"]) == (tabs[name], urls[name])
                refusal = codex.call(
                    "browseCommand",
                    {
                        **params,
                        "type": "navigate_tab_url",
                        "tab_id": foreign,
                        "url": origin + "/foreign",
                    },
                )
                assert "another logical browser group" in refusal["error"]["message"]
            else:
                (tab,) = ordinary(name, "list_tabs")["response"]["response"]["tabs"]
                assert (tab["tab_id"], tab["url"]) == (tabs[name], urls[name])
                refusal = ordinary(name, "navigate", tab_id=foreign, url=origin + "/foreign")
                assert refusal["code"] == "BrowserOwnershipRejected"

        with ThreadPoolExecutor(max_workers=len(callers)) as pool:
            list(pool.map(check, callers, callers[1:] + callers[:1]))
        assert codex.call("ping", params)["result"] == "pong"
        assert status() == generation
        for peer in peers.values():
            reply = peer.call({"type": "browser_client_disconnected", "connection_id": peer.name})
            assert reply["code"] == "BrowserClientDisconnectAcknowledged"
        return generation, tabs
