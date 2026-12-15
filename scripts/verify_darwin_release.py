#!/usr/bin/env python3
"""Check an Apple Silicon standalone archive against Git and an optional installation."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import plistlib
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path
from typing import Any, BinaryIO
from xml.parsers.expat import ExpatError

from _artifact_helpers import canonical_json_bytes, sha256_file
from _cua_node_inputs import ASSEMBLER_SOURCES
from _cua_node_tree import _canonical_json
from _plugin_bundle import DARWIN_ARM64, DARWIN_SERVICE, REPO_ROOT, UNIX_RUNTIME_ENTRYPOINT_PATHS
from _standalone_release_command import (
    PRODUCT_VERSION_ASSIGNMENT,
    STABLE_VERSION_PATTERN,
    VERSION_PATH,
)
from standalone_release import INSTALL_SCRIPTS, _desktop_manifest, _validate_cua_node

PACKAGE = f"sky-cua-{DARWIN_ARM64}"
ATTESTATION = "share/provenance/SKY_CUA_BUILD_ATTESTATION.json"
SERVICE = f"bin/runtimes/{DARWIN_ARM64}/{DARWIN_SERVICE}"
SOURCES = (
    "runtime/cua-node",
    "packages/browser-use",
    "packages/sky-cua-js",
    "resources/release/license-texts",
)
COPIED = (
    "install.py",
    *(f"scripts/{name}" for name in INSTALL_SCRIPTS),
    *(str(path) for path in UNIX_RUNTIME_ENTRYPOINT_PATHS),
    "resources/_native_browser_projection.py",
    "resources/app-instructions",
    "skills/computer-use",
    "skills/browser-use",
)
GENERATED = {
    "lib/node_repl/cli.js": "runtime/cua-node/dist/cli.js",
    "lib/node_modules/@heliasar/browser-use/build/": "packages/browser-use/build/",
    "lib/node_modules/@heliasar/sky-cua/dist/": "packages/sky-cua-js/dist/",
}


class Mismatch(ValueError):
    """Only these diagnostics are safe to include in a receipt."""


def _git(*args: str, data: bytes = b"") -> bytes:
    try:
        return subprocess.check_output(
            ["git", "--no-replace-objects", *args],
            cwd=REPO_ROOT,
            input=data,
            stderr=subprocess.PIPE,
        )
    except subprocess.CalledProcessError:
        raise Mismatch(
            "cannot read expected revision from Git; fetch the commit and tags"
        ) from None


def _revision(expected: str) -> str:
    if expected.startswith("standalone-v") and STABLE_VERSION_PATTERN.fullmatch(
        expected.removeprefix("standalone-v")
    ):
        ref = f"refs/tags/{expected}"
    elif re.fullmatch("[0-9a-f]{40}", expected):
        ref = expected
    else:
        raise Mismatch("expected standalone-vX.Y.Z or a full commit SHA")
    revision = _git("rev-parse", "--verify", f"{ref}^{{commit}}").decode().strip()
    if ref == expected and revision != expected:
        raise Mismatch("expected a commit SHA, not a tag object")
    return revision


def _git_files(revision: str) -> dict[str, bytes]:
    # Read raw blobs, excluding checkout filters, export substitutions and ignored build outputs.
    tree = _git("ls-tree", "-rz", revision, "--", *SOURCES, *ASSEMBLER_SOURCES, *COPIED)
    objects = {}
    for entry in tree.rstrip(b"\0").split(b"\0"):
        metadata, name = entry.split(b"\t", 1)
        path = name.decode()
        if {"node_modules", "out"}.intersection(path.split("/")):
            continue
        mode, _, oid = metadata.split()
        if mode not in {b"100644", b"100755"}:
            raise Mismatch(f"expected regular Git file: {path}")
        objects[path] = oid
    batch = io.BytesIO(_git("cat-file", "--batch", data=b"\n".join(objects.values()) + b"\n"))
    files = {}
    for path in objects:
        size = int(batch.readline().split()[-1])
        files[path] = batch.read(size)
        batch.read(1)  # Git terminates each blob with a newline.
    return files


def _extract(archive: BinaryIO, work: Path) -> set[str]:
    seen = set()
    files = set()
    with tarfile.open(fileobj=archive, mode="r:gz") as source:
        for member in source:
            path = Path(member.name)
            if (
                not path.parts
                or path.parts[0] != PACKAGE
                or ".." in path.parts
                or str(path) != member.name
                or not (member.isdir() or member.isfile())
            ):
                raise Mismatch("unsafe archive member or wrong Darwin package root")
            if path in seen or (member.isfile() and (work / path).exists()):
                raise Mismatch(f"duplicate archive member: {path}")
            seen.add(path)
            source.extract(member, work, filter="data")
            if member.isfile():
                files.add(str(path.relative_to(PACKAGE)))
    return files


def _record(path: str, data: bytes) -> dict[str, Any]:
    return {"path": path, "sha256": hashlib.sha256(data).hexdigest(), "size_bytes": len(data)}


def _compare(label: str, expected: dict[str, Any], actual: dict[str, Any]) -> None:
    for name in sorted(expected.keys() | actual.keys()):
        if name not in actual:
            raise Mismatch(f"{label} missing: {name}")
        if name not in expected:
            raise Mismatch(f"{label} unexpected: {name}")
        if actual[name] != expected[name]:
            raise Mismatch(f"{label} mismatch: {name}")


def _inventory(entries: list[dict[str, Any]]) -> dict[str, Any]:
    result = {}
    for entry in entries:
        name = entry["path"]
        if (
            not isinstance(name, str)
            or name.startswith("/")
            or ".." in name.split("/")
            or str(Path(name)) != name
        ):
            raise Mismatch("unsafe inventory path")
        if name in result:
            raise Mismatch(f"duplicate inventory entry: {name}")
        result[name] = entry
    return result


def _sources(
    root: Path, git: dict[str, bytes], node: dict[str, Any], attestation: dict[str, Any]
) -> None:
    expected = {
        p: _record(p, data)
        for p, data in git.items()
        if p in ASSEMBLER_SOURCES or p.startswith(tuple(s + "/" for s in SOURCES))
    }
    for path, entry in node.items():
        for prefix, source in GENERATED.items():
            if path.startswith(prefix):
                name = source + path[len(prefix) :]
                expected[name] = {**entry, "path": name}
    # Assembly sorts package metadata keys after building the Browser output.
    name = "packages/browser-use/build/package.json"
    if name in expected:
        package = json.loads(
            (root / "lib/node_modules/@heliasar/browser-use/build/package.json").read_bytes()
        )
        original = {
            key: package[key]
            for key in ("name", "version", "private", "type", "exports", "engines")
        }
        expected[name] = _record(name, _canonical_json(original))
    inventory = attestation["source_inventory"]
    _compare("source inventory", expected, _inventory(inventory))
    if (
        hashlib.sha256(canonical_json_bytes(inventory)).hexdigest()
        != attestation["source_inventory_sha256"]
    ):
        raise Mismatch("source_inventory_sha256 mismatch")


def _locks(root: Path, git: dict[str, bytes], hashes: dict[str, str], node: dict[str, Any]) -> None:
    uncovered = {p for p in node if not p.startswith("licenses/")} - {ATTESTATION, "sbom.cdx.json"}
    for name, key in (
        ("runtime-lock.json", "runtime_lock_sha256"),
        ("native-assets.lock.json", "native_assets_lock_sha256"),
    ):
        relative = f"share/locks/{name}"
        uncovered.discard(relative)
        path = root / relative
        data = git[f"runtime/cua-node/{DARWIN_ARM64}/{name}"]
        if path.read_bytes() != data or hashes[key] != hashlib.sha256(data).hexdigest():
            raise Mismatch(f"Git lock mismatch: {name}")
        lock = json.loads(data)
        if lock["release_ready"] is not True or lock["release_blockers"]:
            raise Mismatch(f"lock is not release ready: {name}")
        if name == "runtime-lock.json":
            records = [
                (lock["node"], "bin/node"),
                (lock["npm"], "lib/node_modules/npm"),
                (lock["corepack"], "lib/node_modules/corepack"),
            ]
            items = lock["packages"] + lock["outputs"]
        else:
            records = []
            items = lock["assets"]
        for item, relative in records + [(item, item["destination"]) for item in items]:
            if item["sha256_scope"] == "tree-manifest":
                # Reconstruct the assembler's sorted tree hash from the checked file records.
                prefix = relative + "/"
                paths = sorted(p for p in node if p.startswith(prefix))
                uncovered.difference_update(paths)
                tree = [
                    {
                        "path": p[len(prefix) :],
                        "sha256": node[p]["sha256"],
                        "size_bytes": node[p]["size_bytes"],
                    }
                    for p in paths
                ]
                digest = hashlib.sha256(_canonical_json(tree)).hexdigest()
            else:
                uncovered.discard(relative)
                digest = node.get(relative, {}).get("sha256")
            if digest != item["sha256"]:
                raise Mismatch(f"{name} component mismatch: {relative}")
    if uncovered:
        raise Mismatch(f"unexpected unlocked Node file: {min(uncovered)}")


def _verify(root: Path, files: set[str], expected: str, report: dict[str, Any]) -> None:
    git = _git_files(report["producer_commit"])
    versions = PRODUCT_VERSION_ASSIGNMENT.findall(git[str(VERSION_PATH)].decode())
    if len(versions) != 1 or (
        expected.startswith("standalone-") and expected != f"standalone-v{versions[0]}"
    ):
        raise Mismatch("tag or PRODUCT_VERSION mismatch in Git")
    report["version"] = versions[0]
    release = json.loads((root / "RELEASE.json").read_bytes())
    manifest = json.loads((root / "manifest.json").read_bytes())
    proof = json.loads((root / ATTESTATION).read_bytes())
    for key in ("target", "version"):
        if release[key] != report[key]:
            raise Mismatch(f"RELEASE.json {key} mismatch")
    if manifest["target"] != DARWIN_ARM64 or manifest["source"]["producer"] != "sky-cua":
        raise Mismatch("manifest.json target or producer mismatch")
    if not (
        manifest["source"]["producer_commit"]
        == proof["producer_commit"]
        == report["producer_commit"]
    ):
        raise Mismatch("producer_commit mismatch in manifest or attestation")
    if proof["release_eligible"] is not True:
        raise Mismatch("development archive: release_eligible must be true")
    checksums = manifest["checksums"]
    if checksums["algorithm"] != "sha256":
        raise Mismatch("manifest.json requires sha256")
    node = _inventory(checksums["files"])
    report.update(
        node_files=len(node),
        desktop_files=len(release["sha256"]),
        source_files=len(proof["source_inventory"]),
        package_files=len(files),
    )
    _locks(root, git, checksums["lock_hashes"], node)
    copied = {p for p in git if p in COPIED or p.startswith(tuple(s + "/" for s in COPIED))}
    wanted = copied | set(node) | set(release["sha256"]) | {"RELEASE.json"}
    _compare("archive", dict.fromkeys(wanted), dict.fromkeys(files))
    if ATTESTATION not in node:
        raise Mismatch(f"Node manifest missing: {ATTESTATION}")
    for path, entry in node.items():
        if (root / path).stat().st_size != entry["size_bytes"]:
            raise Mismatch(f"Node size mismatch: {path}")
    try:
        _validate_cua_node(root, DARWIN_ARM64)
    except ValueError as exc:
        path = str(exc).split(": ")[-1]
        if path in node:
            raise Mismatch(f"Node checksum mismatch: {path}") from None
        raise Mismatch("invalid Node runtime, native audit or manifest") from None
    _sources(root, git, node, proof)
    for path in sorted(copied):
        if (root / path).read_bytes() != git[path]:
            raise Mismatch(f"Git payload mismatch: {path}")
    try:
        desktop: dict[str, Any] = _desktop_manifest(root) | {"version": versions[0]}
    except (
        ValueError,
        ExpatError,
        plistlib.InvalidFileException,
        subprocess.CalledProcessError,
    ) as exc:
        raise Mismatch("invalid Darwin executable, service app identity or signature") from exc
    _compare("desktop checksum", desktop["sha256"], release["sha256"])
    _compare("RELEASE.json", desktop, release)
    browser = "lib/node_modules/@heliasar/browser-use/build/browser-client.mjs"
    if node[browser]["sha256"] != release["sha256"]["browser/browser-client.mjs"]:
        raise Mismatch("browser/browser-client.mjs differs from locked Browser")
    report.update(
        release_eligible=True,
        service_sha256=release["sha256"][SERVICE],
        source_sha256=proof["source_inventory_sha256"],
        js_sha256=node["lib/node_modules/@heliasar/sky-cua/dist/index.js"]["sha256"],
    )


def _installed(root: Path, installed: Path, files: set[str]) -> None:
    installed = installed.resolve(strict=True)
    for path in sorted(files):
        target = installed / path
        if target.resolve() != target or not target.is_file():
            raise Mismatch(f"installed file missing or linked: {path}")
        if sha256_file(target) != sha256_file(root / path):
            raise Mismatch(f"installed checksum mismatch: {path}")
        if os.access(root / path, os.X_OK) and not os.access(target, os.X_OK):
            raise Mismatch(f"installed file not executable: {path}")
    # The installer preserves unrelated root entries and other skills.
    directories = {name.split("/")[0] for name in files if "/" in name} - {"skills"}
    directories.update(name for name in COPIED if name.startswith("skills/"))
    for directory in sorted(directories):
        for entry in (installed / directory).rglob("*"):
            path = str(entry.relative_to(installed))
            mode = entry.lstat().st_mode
            if stat.S_ISDIR(mode):
                continue
            # Selecting the service in the privacy picker can leave Finder metadata.
            finder_metadata = entry.name == ".DS_Store" and not mode & 0o111
            if not stat.S_ISREG(mode) or (path not in files and not finder_metadata):
                raise Mismatch(f"installed unexpected file: {path}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--expected", required=True, help="standalone-vX.Y.Z or full commit SHA")
    parser.add_argument("--installed-root", type=Path)
    parser.add_argument("--receipt", type=Path, action="append", default=[])
    args = parser.parse_args(argv)
    report: dict[str, Any] = {"target": DARWIN_ARM64}
    try:
        if sys.platform != "darwin":
            raise Mismatch("run on macOS to verify the app signature")
        report["producer_commit"] = _revision(args.expected)
        with tempfile.TemporaryDirectory() as work, args.archive.open("rb") as archive:
            report["sha256"] = hashlib.file_digest(archive, "sha256").hexdigest()
            archive.seek(0)
            root = Path(work) / PACKAGE
            files = _extract(archive, Path(work))
            _verify(root, files, args.expected, report)
            if args.installed_root:
                _installed(root, args.installed_root, files)
                report["installed_files"] = len(files)
        for index, path in enumerate(args.receipt, 1):
            receipt = json.loads(path.read_bytes())
            if not isinstance(receipt, dict):
                raise Mismatch(f"receipt {index} must be a JSON object")
            required = {"producer_commit", "sha256", "release_eligible"}
            for key in sorted(required | (report.keys() & receipt.keys())):
                if receipt.get(key) != report[key] or type(receipt[key]) is not type(report[key]):
                    raise Mismatch(f"receipt {index} mismatch: {key}")
            if "first_mismatch" in receipt:
                raise Mismatch(f"receipt {index} records a failed check")
    except Mismatch as error:
        report["first_mismatch"] = str(error)
    except FileNotFoundError as error:
        report["first_mismatch"] = (
            f"missing file: {Path(error.filename).name}"
            if error.filename
            else "missing package file"
        )
    except KeyError as error:
        report["first_mismatch"] = f"missing metadata field: {error.args[0]}"
    except (EOFError, ValueError, TypeError, AttributeError, OSError, tarfile.TarError):
        report["first_mismatch"] = "unreadable archive, invalid metadata or malformed receipt"
    print(json.dumps(report, sort_keys=True))
    return int("first_mismatch" in report)


if __name__ == "__main__":
    raise SystemExit(main())
