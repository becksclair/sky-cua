#!/usr/bin/env python3
"""Let a pull request reuse the crates of this repository that `main` compiled.

Usage: ci_workspace_build.py save|restore FILE

The dependency cache leaves these crates out, and Cargo compiles a crate again when a source
file is newer than its output, which every file of a new checkout is. `save` runs on `main`,
which always compiles these crates. It keeps their output with the hash of every file.
`restore` makes files with the same hash older than that output and all others newer, so Cargo
compiles what depends on the others.
"""

from __future__ import annotations

import hashlib
import io
import json
import os
import subprocess
import sys
import tarfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = "sources.json"
LONG_AGO = 946684800  # 2000-01-01


def sources() -> dict[str, dict[str, str]]:
    """What the compiler can read: the bytes of every tracked file, and where links point."""
    listed = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT, encoding="utf-8")
    found: dict[str, dict[str, str]] = {"files": {}, "links": {}}
    for name in filter(None, listed.split("\0")):
        path = ROOT / name
        if path.is_symlink():
            found["links"][name] = os.readlink(path)
        else:
            found["files"][name] = hashlib.sha256(path.read_bytes()).hexdigest()
    return found


def save(file: Path) -> None:
    checkout = (ROOT / "Cargo.lock").stat().st_mtime  # Restored dependencies are older.
    with tarfile.open(file, "w") as archive:
        manifest = tarfile.TarInfo(MANIFEST)
        content = json.dumps(sources()).encode()
        manifest.size = len(content)
        archive.addfile(manifest, io.BytesIO(content))
        for path in sorted((ROOT / "target").rglob("*")):
            if path.is_file() and path.stat().st_mtime > checkout:
                archive.add(path, path.relative_to(ROOT))


def restore(file: Path) -> None:
    now = sources()
    with tarfile.open(file) as archive:
        manifest = archive.extractfile(MANIFEST)
        assert manifest
        built = json.load(manifest)
        if built["links"] != now["links"]:
            # Cargo looks at the age of the file behind a link, not at the link.
            print("a symbolic link differs, so nothing is reused")
            return
        outputs = [member for member in archive if member.name != MANIFEST]
        archive.extractall(ROOT, outputs, filter="data")

    # `main` may have compiled these crates after this checkout.
    newer = max([time.time(), *(member.mtime + 1 for member in outputs)])
    differ = 0
    for name, digest in now["files"].items():
        same = built["files"].get(name) == digest
        differ += not same
        age = LONG_AGO if same else newer
        os.utime(ROOT / name, (age, age))
    print(f"{differ} of {len(now['files'])} files differ from the restored build")


if __name__ == "__main__":
    {"save": save, "restore": restore}[sys.argv[1]](Path(sys.argv[2]))
