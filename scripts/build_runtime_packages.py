#!/usr/bin/env python3
"""Build the sky-cua release runtime binaries for one platform.

Part of the multi-platform cross-build staging path, not a marketplace step: a
CI matrix (or a developer on each native host) runs this per platform because
`build_plugin.py` builds current-platform binaries only and the workspace does
not cross-compile. The freshly built binaries are then staged per platform by
`package_runtime_artifact.py` and merged into a single fat bundle by
`_plugin_bundle.merge_runtime_artifacts`. The standalone Linux build does not
use this path; it remains the assembly route a future multi-platform or Windows
artifact would consume.
"""

from __future__ import annotations

import argparse
import subprocess

import build_plugin
from _plugin_bundle import current_runtime_platform


def build_runtime_packages(platform_id: str) -> None:
    subprocess.run(
        build_plugin.cargo_build_command(platform_id),
        cwd=build_plugin.REPO_ROOT,
        env=build_plugin.release_cargo_env(platform_id),
        check=True,
    )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Build all release runtime packages for one sky-cua platform."
    )
    parser.add_argument(
        "--platform",
        default=current_runtime_platform(),
        help="Runtime platform id: linux-x64, linux-arm64, darwin-arm64, or windows-x64.",
    )
    args = parser.parse_args()
    build_runtime_packages(args.platform)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
