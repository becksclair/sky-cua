"""Small, non-runnable native component for standalone packaging tests."""

from __future__ import annotations

import hashlib
import json
import struct
from pathlib import Path


def write_cua_node(root: Path, target: str) -> Path:
    header = (
        struct.pack("<8I", 0xFEEDFACF, 0x0100000C, 0, 2, 0, 0, 0, 0)
        if target == "darwin-arm64"
        else b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\0" + bytes(12)
    )
    files = {}
    for name in (
        "bin/node",
        "bin/node_repl",
        "lib/node_repl/cli.js",
        "lib/node_modules/@heliasar/sky-cua/package.json",
        "lib/node_modules/@heliasar/sky-cua/dist/index.js",
        "lib/node_modules/@heliasar/browser-use/package.json",
        "lib/node_modules/@heliasar/browser-use/build/browser-client.mjs",
        "lib/node_modules/package/index.js",
        "lib/node_modules/package/addon.node",
        "share/playwright/README",
        "licenses/NOTICE",
        "sbom.cdx.json",
        "share/locks/runtime-lock.json",
        "share/locks/native-assets.lock.json",
    ):
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if name.startswith("bin/"):
            path.write_bytes(header + name.encode())
            path.chmod(0o755)
        elif name.startswith("share/locks/"):
            audited = (
                [files["bin/node"], files["bin/node_repl"]]
                if name.endswith("/runtime-lock.json")
                else [files["lib/node_modules/package/addon.node"]]
            )
            path.write_text(
                json.dumps(
                    {
                        "target": target,
                        "native_dependency_audit": {
                            "status": "passed",
                            "files": audited,
                        },
                    }
                )
            )
        else:
            path.write_text(json.dumps({"target": target}))
        files[name] = {"path": name, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
    (root / "manifest.json").write_text(
        json.dumps(
            {
                "runtime_name": "cua_node",
                "target": target,
                "checksums": {"files": list(files.values())},
            }
        )
    )
    return root
