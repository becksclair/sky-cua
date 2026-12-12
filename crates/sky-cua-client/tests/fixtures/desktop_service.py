#!/usr/bin/env python3
"""Replay synthetic desktop responses on the staged client's private socket."""

import json
import os
import signal
import socket
from pathlib import Path

signal.alarm(30)
path = os.environ["SKY_CUA_SERVICE_SOCKET_PATH"]
root = Path(path).parent
health = {
    "type": "health",
    "ok": True,
    "service_socket": path,
    "capabilities": ["browser_control.mode=browse"],
    "desktop_env": dict(os.environ),
    "browser_env": dict(os.environ),
}

with socket.socket(socket.AF_UNIX) as server:
    server.bind(path)
    server.listen()
    while True:
        conn, _ = server.accept()
        with conn, conn.makefile("rb") as requests:
            for line in requests:
                kind = json.loads(line)["type"]
                if kind in ("health", "browser_client_disconnected"):
                    conn.sendall(json.dumps(health).encode() + b"\n")
                    if kind == "browser_client_disconnected":
                        raise SystemExit
                else:
                    assert kind in ("appshot_capture", "screenshot", "browser")
                    conn.sendall((root / kind).read_bytes() + b"\n")
