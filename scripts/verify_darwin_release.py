#!/usr/bin/env python3
"""Check an Apple Silicon archive against Git, an installation or a tested candidate."""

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
import tomllib
from pathlib import Path
from typing import Any, BinaryIO, NamedTuple
from xml.parsers.expat import ExpatError

from _artifact_helpers import canonical_json_bytes, sha256_file
from _cua_node_inputs import ASSEMBLER_SOURCES
from _cua_node_tree import _canonical_json
from _plugin_bundle import (
    DARWIN_APP,
    DARWIN_ARM64,
    DARWIN_SERVICE,
    REPO_ROOT,
    UNIX_RUNTIME_ENTRYPOINT_PATHS,
)
from _standalone_release_command import (
    PRODUCT_VERSION_ASSIGNMENT,
    STABLE_VERSION_PATTERN,
    VERSION_PATH,
    parse_stable_version,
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
    "lib/node_modules/@heliasar/office-tools/index.mjs": "runtime/cua-node/dist/office-tools.mjs",
    "lib/node_modules/@heliasar/browser-use/build/": "packages/browser-use/build/",
    "lib/node_modules/@heliasar/sky-cua/dist/": "packages/sky-cua-js/dist/",
}

PROVENANCE = "licenses/PROVENANCE.json"
SBOM = "sbom.cdx.json"
RUNTIME_LOCK = "share/locks/runtime-lock.json"

# The longest matching path names a file's component. A trailing "/" covers a folder.
COMPONENTS = {
    "rust_service": ("bin/sky-cua-service", f"bin/runtimes/{DARWIN_ARM64}/{DARWIN_APP}/"),
    "rust_client": ("bin/sky-cua-client", f"bin/runtimes/{DARWIN_ARM64}/sky-cua-client"),
    "rust_overlay_host": (
        "bin/sky-cua-overlay-host",
        f"bin/runtimes/{DARWIN_ARM64}/sky-cua-overlay-host",
    ),
    "cua_node": ("bin/node", "bin/node_repl", "lib/", "share/", "licenses/"),
    "browser_client": (
        "browser/browser-client.mjs",
        "lib/node_modules/@heliasar/browser-use/",
    ),
    "sky_cua_js": ("lib/node_modules/@heliasar/sky-cua/",),
    "skills": ("skills/",),
    "installer": ("install.py", "scripts/", "resources/"),
}
# These repeat the hashes of other files or name the producer, so they change with
# any of them. The checks above bind them to the payload, and the suites that read
# them run on every new archive.
DERIVED = (
    ATTESTATION,
    PROVENANCE,
    SBOM,
    "licenses/LICENSES.json",
    "manifest.json",
    "RELEASE.json",
)

# Git inputs of the debug binaries and probes that some suites compile.
RUST_SOURCES = (
    ".cargo",
    ".config",
    "Cargo.lock",
    "Cargo.toml",
    "crates",
    "rust-toolchain.toml",
)
ADAPTER = ".sky-box.toml"
HARNESS = (ADAPTER, "scripts/macos_desktop_smoke.py", "scripts/macos_qa")


class Suite(NamedTuple):
    """What a macOS QA suite exercises. Any change to it calls for a fresh run."""

    components: tuple[str, ...]
    source: bool = False  # runs probes or daemons compiled from the checkout

    @property
    def archive(self) -> bool:
        """Whether the suite runs files from the archive under test."""
        return not self.source or "installer" in self.components


RUST = ("rust_service", "rust_client", "rust_overlay_host")
INSTALLED = (*RUST, "installer")
REPL = (*INSTALLED, "cua_node", "sky_cua_js")
WHOLE = tuple(COMPONENTS)
SUITES = {
    # Debug builds. A changed release binary also reruns them, since it can mean
    # a different toolchain with the same sources.
    **dict.fromkeys(
        (
            "appshot",
            "ax-revisions",
            "cold",
            "compact-context",
            "dialogs",
            "guidance",
            "menu",
            "native-timing",
            "observation",
            "operator",
            "overlay",
            "presence",
            "preview",
            "preview-regions",
            "scroll",
            "takeover",
        ),
        Suite(RUST, source=True),
    ),
    # The installed client and service.
    **dict.fromkeys(
        (
            "cua-cancellation",
            "display-recovery",
            "exclusion",
            "launch",
            "operator-soak",
            "signed-observation",
        ),
        Suite(INSTALLED),
    ),
    "shortcuts": Suite(INSTALLED, source=True),
    "panel-recovery": Suite(("rust_overlay_host",)),
    # The installed Node REPL as well.
    **dict.fromkeys(
        (
            "background_editor",
            "background_only",
            "background_pointer",
            "background_typing",
            "background_web",
            "checked-effects",
            "cross-drag",
            "cua",
            "cua-denied",
            "cua-screen-only",
            "effects",
            "fast-actions",
            "gestures",
            "indexed",
            "sequence",
            "webkit_foreground",
        ),
        Suite(REPL),
    ),
    "appshot-fence": Suite(REPL, source=True),
    "dialogs-installed": Suite(REPL, source=True),
    # The package as a whole.
    **dict.fromkeys(
        ("browse", "packaging", "upgrade", "upgrade-denied", "upgrade-continuity"), Suite(WHOLE)
    ),
}
# They bind the archive's identity, its installation and its receipts.
ALWAYS_FRESH = ("packaging", "upgrade", "upgrade-denied")

# Harness files that only these suites load. Any other harness file is shared, and a
# change to it reruns everything.
HARNESS_OWNERS = {
    f"scripts/macos_qa/{name}": owners
    for names, owners in (
        (
            ("BrowseToolbar.swift", "browse.mjs", "browse.py", "browse_profiles.py"),
            ("browse",),
        ),
        (("approve_in_guest.py",), ("cua", "cua-screen-only", "exclusion", "launch", "upgrade")),
        (("checked_effects.py",), ("checked-effects",)),
        (("ColdCover.swift", "cold.html", "cold.py"), ("cold",)),
        (("CompactContext.swift",), ("compact-context",)),
        (("CrossDrag.swift", "cross_drag.py"), ("cross-drag",)),
        (("DisplayRecovery.swift", "display_recovery.py"), ("display-recovery",)),
        (("Effects.swift",), ("checked-effects", "effects", "fast-actions")),
        (("effects.py",), ("checked-effects", "effects", "fast-actions", "sequence")),
        (("exclusion.py", "record_exclusion.py"), ("exclusion",)),
        (("fast_actions.py",), ("fast-actions",)),
        (("Fence.swift", "fence.py"), ("appshot-fence",)),
        (("Gestures.swift", "installed_gestures.py"), ("gestures",)),
        (("guidance.py",), ("guidance",)),
        (("Indexed.swift", "indexed.py"), ("indexed",)),
        (("LaunchFixture.swift",), ("launch",)),
        (("Operator.swift",), ("operator", "operator-soak")),
        (("operator_session.py",), ("operator",)),
        (("operator_soak.py",), ("operator-soak",)),
        (("PanelRecovery.swift", "panel_guest.py"), ("panel-recovery",)),
        (("RegionStage.swift", "RegionTransfer.swift", "preview_regions.py"), ("preview-regions",)),
        (("ScrollFixture.swift",), ("scroll",)),
        (("Sequence.swift", "sequence.py"), ("fast-actions", "sequence")),
        (("SignedObservation.swift", "signed_observation.py"), ("signed-observation",)),
        (("Timing.swift", "timing.html", "timing.py"), ("native-timing",)),
        (("preview.py",), ("preview",)),
        (("takeover.py",), ("takeover",)),
        (("upgrade.py",), ("browse", "upgrade", "upgrade-denied")),
        (("upgrade_continuity.py",), ("upgrade-continuity",)),
        (("WebKitProbe.swift",), ("webkit_foreground",)),
    )
    for name in names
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


def _tree(revision: str, *paths: str, recursive: bool = False) -> dict[str, str]:
    """Git object IDs of the paths that exist at the revision."""
    flags = "-rz" if recursive else "-z"
    entries = _git("ls-tree", flags, revision, "--", *paths).rstrip(b"\0").split(b"\0")
    rows = [entry.split(b"\t", 1) for entry in entries if entry]
    # The mode matters too: an executable bit changes what a script does.
    return {name.decode(): b" ".join(meta.split()[::2]).decode() for meta, name in rows}


def qa_inputs(revision: str) -> dict[str, dict[str, str]]:
    """Git identities of everything outside the archive that decides a QA result."""
    harness: dict[str, str] = {}
    if _tree(revision, ADAPTER):
        adapter = tomllib.loads(_git("cat-file", "blob", f"{revision}:{ADAPTER}").decode())
        staged = [path for path in adapter["stage"] if path != "target/macos-qa"]
        harness = _tree(revision, *HARNESS, *staged, recursive=True)
    return {"harness": harness, "sources": _tree(revision, *RUST_SOURCES)}


def _extract(archive: BinaryIO, work: Path) -> tuple[set[str], dict[str, int]]:
    modes = {}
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
            if member.name in modes or (member.isfile() and (work / path).exists()):
                raise Mismatch(f"duplicate archive member: {path}")
            modes[member.name] = member.mode
            source.extract(member, work, filter="data")
            if member.isfile():
                files.add(str(path.relative_to(PACKAGE)))
    return files, modes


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
    uncovered = {p for p in node if not p.startswith("licenses/")} - {ATTESTATION, SBOM}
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


def _component(path: str) -> str | None:
    matches = [
        (len(prefix), name)
        for name, prefixes in COMPONENTS.items()
        for prefix in prefixes
        if path == prefix or (prefix.endswith("/") and path.startswith(prefix))
    ]
    return max(matches)[1] if matches else None


def _component_bytes(root: Path, path: str) -> bytes:
    """A file's contents without the facts that belong to the release or another component."""
    data = (root / path).read_bytes()
    if path == str(VERSION_PATH):
        # Every release changes this line. The suites in ALWAYS_FRESH cover it.
        return PRODUCT_VERSION_ASSIGNMENT.sub("", data.decode()).encode()
    if path == RUNTIME_LOCK:
        lock = json.loads(data)
        lock["packages"] = [
            item for item in lock["packages"] if _component(item["destination"] + "/") == "cua_node"
        ]
        return canonical_json_bytes(lock)
    return data


def _components(root: Path, files: set[str], modes: dict[str, int]) -> dict[str, Any]:
    entries: dict[str, list[list[str]]] = {name: [] for name in COMPONENTS}
    unclassified = []
    for path in sorted(files.difference(DERIVED)):
        name = _component(path)
        if name is None:
            unclassified.append(path)
            continue
        digest = hashlib.sha256(_component_bytes(root, path)).hexdigest()
        entries[name].append([path, oct(modes[f"{PACKAGE}/{path}"]), digest])
    digests = {
        name: hashlib.sha256(canonical_json_bytes(rows)).hexdigest()
        for name, rows in entries.items()
    }
    return {"components": digests, "unclassified_files": unclassified}


def _changes(before: Any, after: Any) -> list[str] | None:
    """Names that differ, or None when either side recorded nothing to compare."""
    if not (isinstance(before, dict) and isinstance(after, dict) and before and after):
        return None
    return sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))


def compare_components(before: dict[str, Any], after: dict[str, Any]) -> dict[str, Any]:
    """Decide which suites may reuse a passing receipt from the earlier archive.

    Anything missing or unrecognized reruns every suite it could affect. The result
    covers the archive and the Git inputs only. The caller still has to match the
    arguments, external inputs and guest of each earlier run.
    """
    reasons: dict[str, list[str]] = {name: [] for name in SUITES}

    def rerun(suites: Any, reason: str) -> None:
        for name in suites:
            reasons[name].append(reason)

    components = _changes(before.get("components"), after.get("components"))
    if components is None or any(
        report["components"].keys() != COMPONENTS.keys() for report in (before, after)
    ):
        rerun(SUITES, "component digests are missing or incomplete")
        components = list(COMPONENTS)
    for name in components:
        rerun((s for s, suite in SUITES.items() if name in suite.components), f"changed {name}")
    for report in (before, after):
        unclassified = report.get("unclassified_files")
        if unclassified is None:
            rerun(SUITES, "file classification is missing")
        elif unclassified:
            rerun(SUITES, f"unclassified archive file {unclassified[0]}")

    harness = _changes(before.get("harness"), after.get("harness"))
    if harness is None:
        rerun(SUITES, "harness inputs are missing")
    for path in harness or ():
        rerun(HARNESS_OWNERS.get(path, SUITES), f"changed {path}")
    sources = _changes(before.get("sources"), after.get("sources"))
    compiled = [name for name, suite in SUITES.items() if suite.source]
    if sources is None:
        rerun(compiled, "source inputs are missing")
    for path in sources or ():
        rerun(compiled, f"changed {path}")

    if not before.get("sha256") or before.get("sha256") != after.get("sha256"):
        rerun(ALWAYS_FRESH, "checks the identity and installation of each archive")
    return {
        "baseline_sha256": before.get("sha256"),
        "unchanged_components": sorted(COMPONENTS.keys() - set(components)),
        "changed_components": components,
        "changed_harness": harness,
        "changed_sources": sources,
        "reusable_suites": sorted(name for name, why in reasons.items() if not why),
        "required_suites": {
            name: list(dict.fromkeys(why)) for name, why in sorted(reasons.items()) if why
        },
    }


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


def _check_archive(
    path: Path,
    work: Path,
    expected: str,
    report: dict[str, Any],
    receipts: list[Path],
    installed: Path | None = None,
) -> tuple[set[str], dict[str, int]]:
    report["producer_commit"] = _revision(expected)
    with path.open("rb") as archive:
        report["sha256"] = hashlib.file_digest(archive, "sha256").hexdigest()
        archive.seek(0)
        files, modes = _extract(archive, work)
    _verify(work / PACKAGE, files, expected, report)
    report.update(_components(work / PACKAGE, files, modes), **qa_inputs(report["producer_commit"]))
    if installed:
        _installed(work / PACKAGE, installed, files)
        report["installed_files"] = len(files)
    for index, receipt_path in enumerate(receipts, 1):
        receipt = json.loads(receipt_path.read_bytes())
        if not isinstance(receipt, dict):
            raise Mismatch(f"receipt {index} must be a JSON object")
        required = {"producer_commit", "sha256", "release_eligible"}
        for key in sorted(required | (report.keys() & receipt.keys())):
            if receipt.get(key) != report[key] or type(receipt[key]) is not type(report[key]):
                raise Mismatch(f"receipt {index} mismatch: {key}")
        if "first_mismatch" in receipt:
            raise Mismatch(f"receipt {index} records a failed check")
    return files, modes


def _candidate_parent(tag: str, revision: str) -> str:
    if _git("cat-file", "-t", f"refs/tags/{tag}").strip() != b"tag":
        raise Mismatch("comparison requires the annotated release tag")
    parents = _git("show", "-s", "--format=%P", revision).decode().split()
    if len(parents) != 1:
        raise Mismatch("the release must have one candidate parent")
    parent = parents[0]
    changes = _git("diff-tree", "-r", "--no-renames", "--name-only", "-z", parent, revision)
    old_mode, new_mode = (
        _git("ls-tree", ref, "--", str(VERSION_PATH)).split(b" ", 1)[0]
        for ref in (parent, revision)
    )
    if old_mode != new_mode or changes != os.fsencode(VERSION_PATH) + b"\0":
        raise Mismatch("release changes more than the standalone version")
    return parent


def _compare_candidate(
    tested: Path, released: Path, files: set[str], before: dict[str, Any], after: dict[str, Any]
) -> dict[str, Any]:
    """Permit only the producer and version substitutions and their dependent hashes."""
    if parse_stable_version(before["version"]) >= parse_stable_version(after["version"]):
        raise Mismatch("standalone version did not increase")

    linked = (ATTESTATION, PROVENANCE, SBOM)
    changes = (*linked, "manifest.json", "RELEASE.json", str(VERSION_PATH))
    identical = {}
    for name in sorted(files.difference(changes)):
        digest = sha256_file(tested / name)
        if sha256_file(released / name) != digest:
            raise Mismatch(f"candidate payload mismatch: {name}")
        identical[name] = digest

    # Derive the new bytes from the old in dependency order. Re-serializing the
    # JSON instead could conceal other changes, including duplicate keys.
    producer = (before["producer_commit"], after["producer_commit"])
    version = (f'"{before["version"]}"', f'"{after["version"]}"')
    metadata: dict[str, tuple[str, str]] = {}
    for path in changes:
        original = (tested / path).read_bytes()
        if path in linked:
            record = json.loads(original)
            if path == SBOM:
                commits = [
                    prop["value"]
                    for prop in record["metadata"]["properties"]
                    if prop["name"] == "sky-cua:producer-commit"
                ]
            else:
                commits = [record["producer_commit"]]
            if commits != [producer[0]]:
                raise Mismatch(f"candidate producer mismatch: {path}")
        substitutions = [version if path in ("RELEASE.json", str(VERSION_PATH)) else producer]
        if path == "manifest.json":
            substitutions.extend(metadata[name] for name in linked)
        elif path == "RELEASE.json":
            substitutions.append(metadata["manifest.json"])
        expected = original
        for old, new in substitutions:
            if expected.count(old.encode()) != 1:
                raise Mismatch(f"ambiguous release metadata: {path}")
            expected = expected.replace(old.encode(), new.encode())
        if (released / path).read_bytes() != expected:
            raise Mismatch(f"non-version change: {path}")
        metadata[path] = (
            hashlib.sha256(original).hexdigest(),
            hashlib.sha256(expected).hexdigest(),
        )

    return {
        "candidate": before,
        "metadata_sha256_before_after": metadata,
        "identical_files": len(identical),
        "identical_sha256": identical,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--expected", required=True, help="standalone-vX.Y.Z or full commit SHA")
    parser.add_argument("--installed-root", type=Path)
    parser.add_argument("--receipt", type=Path, action="append", default=[])
    parser.add_argument(
        "--candidate-archive", type=Path, help="fully tested parent of the release tag"
    )
    parser.add_argument(
        "--candidate-receipt",
        type=Path,
        action="append",
        default=[],
        help="require a matching candidate archive receipt (repeatable)",
    )
    parser.add_argument(
        "--compare-components",
        type=Path,
        metavar="REPORT",
        help="earlier report from this command. Lists the QA suites that must run again",
    )
    args = parser.parse_args(argv)
    report: dict[str, Any] = {"target": DARWIN_ARM64}
    try:
        if sys.platform != "darwin":
            raise Mismatch("run on macOS to verify the app signature")
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            files, modes = _check_archive(
                args.archive, folder, args.expected, report, args.receipt, args.installed_root
            )
            if args.candidate_archive or args.candidate_receipt:
                if not (
                    args.candidate_archive
                    and args.candidate_receipt
                    and args.expected.startswith("standalone-v")
                ):
                    raise Mismatch(
                        "comparison requires a release tag, candidate archive and candidate receipt"
                    )
                if args.compare_components:
                    raise Mismatch("--candidate-archive already compares the components")
                parent = _candidate_parent(args.expected, report["producer_commit"])
                candidate: dict[str, Any] = {"target": DARWIN_ARM64}
                tested = folder / "tested"
                previous, previous_modes = _check_archive(
                    args.candidate_archive, tested, parent, candidate, args.candidate_receipt
                )
                _compare("archive mode", previous_modes, modes)
                if previous != files:
                    raise Mismatch("candidate and release file types differ")
                report["candidate_comparison"] = _compare_candidate(
                    tested / PACKAGE, folder / PACKAGE, files, candidate, report
                )
                report["component_comparison"] = compare_components(candidate, report)
            elif args.compare_components:
                prior = json.loads(args.compare_components.read_bytes())
                if (
                    not isinstance(prior, dict)
                    or prior.get("release_eligible") is not True
                    or prior.get("target") != DARWIN_ARM64
                    or "first_mismatch" in prior
                ):
                    raise Mismatch("--compare-components needs a passing archive report")
                report["component_comparison"] = compare_components(prior, report)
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
