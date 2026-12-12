"""Provision a native cua_node seed from public, integrity-locked inputs before offline assembly."""

from __future__ import annotations

import argparse
import base64
import hashlib
import io
import json
import re
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
from pathlib import Path

from _cua_node_inputs import (
    INPUTS,
    NODE_ARCHIVE_SHA256,
    NODE_PLATFORM,
    NODE_VERSION,
    PREPARED_PACKAGE_IMPORTS,
    TARGET,
)
from _cua_node_packages import _extract_package
from _cua_node_tree import AssemblyError, _canonical_json, _normalize_tree, _tree_hash
from _plugin_bundle import REPO_ROOT

RUNTIME = REPO_ROOT / "runtime/cua-node"


def fetch(directory: Path, url: str, digest: str, offline: bool) -> Path:
    archive = directory / url.rsplit("/", 1)[1]
    if not archive.exists() and not offline:
        with urllib.request.urlopen(url, timeout=120) as response, archive.open("xb") as target:
            shutil.copyfileobj(response, target)
    if not archive.is_file() or archive.is_symlink():
        raise AssemblyError(f"missing regular archive: {archive}")
    with archive.open("rb") as source:
        actual = hashlib.file_digest(source, "sha512" if len(digest) == 128 else "sha256")
    if actual.hexdigest() != digest:
        raise AssemblyError(f"integrity mismatch for {archive.name}")
    return archive


def prepare(seed: Path, archives: Path, *, offline: bool) -> None:
    archives.mkdir(parents=True, exist_ok=True)
    seed.mkdir(parents=True)
    prefix = f"node-v{NODE_VERSION}-{NODE_PLATFORM}"
    node = fetch(
        archives,
        f"https://nodejs.org/dist/v{NODE_VERSION}/{prefix}.tar.xz",
        NODE_ARCHIVE_SHA256,
        offline,
    )
    with tarfile.open(node) as tar:
        for member, relative in (
            ("bin/node", "bin/node"),
            ("LICENSE", "licenses/Node.js-LICENSE.txt"),
        ):
            target = seed / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            source = tar.extractfile(f"{prefix}/{member}")
            if source is None:
                raise AssemblyError(f"missing Node archive member: {member}")
            with source, target.open("xb") as output:
                shutil.copyfileobj(source, output)

    packages = json.loads((INPUTS / "production/package-lock.json").read_text())["packages"]
    prepared = {package.name for package in PREPARED_PACKAGE_IMPORTS}
    modules = seed / "lib/node_modules"
    for path, entry in packages.items():
        if not path or entry.get("inBundle"):
            continue
        name = path.removeprefix("node_modules/")
        if name in prepared or name == "@heliasar/sky-cua":
            continue
        if not re.fullmatch(r"(?:@[\w.-]+/)?[\w-][\w.-]*", name):
            raise AssemblyError(f"unexpected package path: {path}")
        url = f"https://registry.npmjs.org/{name}/-/{name.split('/')[-1]}-{entry['version']}.tgz"
        if entry["resolved"] != url or not entry["integrity"].startswith("sha512-"):
            raise AssemblyError(f"unlocked registry package: {name}")
        digest = base64.b64decode(entry["integrity"][7:], validate=True).hex()
        if len(digest) != 128:
            raise AssemblyError(f"invalid npm integrity: {name}")
        _extract_package(fetch(archives, url, digest, offline), modules / name)

    data = seed / "share"
    (data / "playwright").mkdir(parents=True)
    (data / "tessdata").mkdir()
    assets = json.loads((INPUTS / "native-assets.lock.json").read_text())["assets"]
    for language in ("eng", "osd"):
        asset = next(item for item in assets if item["id"] == f"tessdata-{language}")
        url = f"https://raw.githubusercontent.com/tesseract-ocr/tessdata/{asset['version']}/{language}.traineddata"
        shutil.copyfile(
            fetch(archives, url, asset["sha256"], offline),
            data / "tessdata" / f"{language}.traineddata",
        )
    # PDF.js 6 ships Liberation 1.07.4. Use OFL 2.1.5 in both module and data trees.
    fonts = modules / "pdfjs-dist/standard_fonts"
    archive = fetch(
        archives,
        "https://deb.debian.org/debian/pool/main/f/fonts-liberation/fonts-liberation_2.1.5-3_all.deb",
        "3d5c47480067b9615f6bf9b0eda6eefcab9d837af609827015445e8e759b5b8c",
        offline,
    )
    payload = subprocess.check_output(["ar", "p", str(archive), "data.tar.xz"])
    with tarfile.open(fileobj=io.BytesIO(payload)) as tar:
        for style in ("Bold", "BoldItalic", "Italic", "Regular"):
            filename = f"LiberationSans-{style}.ttf"
            font = tar.extractfile(f"./usr/share/fonts/truetype/liberation/{filename}")
            if font is None:
                raise AssemblyError(f"missing font: {filename}")
            with font:
                (fonts / filename).write_bytes(font.read())
    shutil.copyfile(
        RUNTIME / "compliance/notices/pdfjs-standard-fonts.LICENSE_LIBERATION",
        fonts / "LICENSE_LIBERATION",
    )
    for folder in ("cmaps", "standard_fonts"):
        shutil.copytree(modules / "pdfjs-dist" / folder, data / "pdfjs" / folder)

    (seed / "manifest.json").write_bytes(
        _canonical_json({"target": TARGET, "node_version": NODE_VERSION})
    )
    _normalize_tree(seed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archives", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--target", choices=[TARGET], default=TARGET, help="Native build target")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.output.parent) as scratch:
        candidate = Path(scratch) / "seed"
        prepare(candidate, args.archives, offline=args.offline)
        digest, size, count = _tree_hash(candidate)
        print(f"sha256={digest} size_bytes={size} file_count={count}")
        if args.output.exists() or args.output.is_symlink():
            raise SystemExit("output must be a new directory")
        candidate.rename(args.output)
