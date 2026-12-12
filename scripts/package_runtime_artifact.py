#!/usr/bin/env python3
"""Stage one platform's freshly built sky-cua runtime binaries as an artifact.

Copies `target/release/<binary>` into `<output-root>/<platform>/` so a CI matrix
can upload one artifact per platform. `_plugin_bundle.merge_runtime_artifacts`
later merges the per-platform artifact set into a single multi-platform bundle.
Marketplace-independent cross-build staging infrastructure: it is not consumed
by the standalone Linux install path and is retained for multi-platform/Windows
packaging (see `build_runtime_packages.py`).
"""

from __future__ import annotations

import argparse
import shutil
from pathlib import Path

from _plugin_bundle import (
    BUILD_STAMP_SUFFIX,
    DARWIN_ARM64,
    DARWIN_SERVICE,
    REPO_ROOT,
    current_runtime_platform,
    ensure_executable,
    platform_runtime_binary_base_names,
    runtime_binary_source_name,
    sign_darwin_service,
    validate_darwin_runtime,
)
from deploy_freshness import write_build_stamp


def package_runtime_artifact(platform_id: str, output_root: Path) -> Path:
    binary_names = platform_runtime_binary_base_names(platform_id)
    if platform_id == DARWIN_ARM64:
        validate_darwin_runtime(REPO_ROOT / "target/release", raw=True)
    artifact_root = output_root / platform_id
    if artifact_root.exists():
        shutil.rmtree(artifact_root)
    artifact_root.mkdir(parents=True, exist_ok=True)
    for binary_name in binary_names:
        source_name = runtime_binary_source_name(platform_id, binary_name)
        source = REPO_ROOT / "target" / "release" / source_name
        if not source.exists():
            raise FileNotFoundError(f"runtime binary not found: {source}")
        if binary_name == "sky-cua-client":
            write_build_stamp(source)
        destination = artifact_root / source_name
        if platform_id == DARWIN_ARM64 and source_name == DARWIN_SERVICE.name:
            destination = artifact_root / DARWIN_SERVICE
            destination.parent.mkdir(parents=True)
        shutil.copy2(source, destination)
        source_stamp = source.with_name(source.name + BUILD_STAMP_SUFFIX)
        if source_stamp.exists():
            shutil.copy2(source_stamp, destination.with_name(destination.name + BUILD_STAMP_SUFFIX))
        if not destination.name.endswith(".exe"):
            ensure_executable(destination)
    if platform_id == DARWIN_ARM64:
        sign_darwin_service(artifact_root)
    return artifact_root


def main() -> int:
    parser = argparse.ArgumentParser(description="Package one sky-cua runtime artifact.")
    parser.add_argument(
        "--platform",
        default=current_runtime_platform(),
        help="Runtime platform id: linux-x64, linux-arm64, darwin-arm64, or windows-x64.",
    )
    parser.add_argument(
        "--output-root",
        type=Path,
        default=REPO_ROOT / "artifacts" / "runtime",
        help="Directory that will receive <platform>/ binaries.",
    )
    args = parser.parse_args()
    print(package_runtime_artifact(args.platform, args.output_root.resolve()))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
