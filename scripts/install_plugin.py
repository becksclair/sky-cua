#!/usr/bin/env python3
from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

from _install_shared import enabled_skill_names as durable_enabled_skill_names
from _plugin_bundle import (
    DARWIN_ARM64,
    DEFAULT_CODEX_HOME,
    DIST_PLUGIN_ROOT,
    compat_plugin_targets_payload,
    copytree_replace_preserving_platform_binaries,
    current_runtime_platform,
    ensure_bundle_structure,
    installed_plugin_root,
    mark_darwin_service_installed,
    remove_path,
    update_codex_config,
)


def install_bundle(bundle_root: Path, destination: Path, symlink: bool) -> None:
    ensure_bundle_structure(bundle_root)
    destination.parent.mkdir(parents=True, exist_ok=True)
    if symlink:
        remove_path(destination)
        os.symlink(bundle_root, destination, target_is_directory=True)
    else:
        copytree_replace_preserving_platform_binaries(bundle_root, destination)
    ensure_bundle_structure(destination)
    if current_runtime_platform() == DARWIN_ARM64:
        mark_darwin_service_installed(destination / "bin/runtimes" / DARWIN_ARM64)


def run_browser_preflight(destination: Path, codex_home: Path) -> None:
    if sys.platform != "linux":
        return
    preflight = destination / "resources" / "browser_preflight.py"
    if not preflight.exists():
        return
    subprocess.run(
        [sys.executable, str(preflight), "--codex-home", str(codex_home)],
        check=True,
        stdout=sys.stdout,
        stderr=sys.stderr,
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Install the built sky-cua plugin into ~/.codex.")
    parser.add_argument(
        "--bundle-root",
        type=Path,
        default=DIST_PLUGIN_ROOT,
        help="Path to a built bundle (default: dist/plugin/sky-cua).",
    )
    parser.add_argument(
        "--codex-home",
        type=Path,
        default=DEFAULT_CODEX_HOME,
        help="Codex home directory to install into (default: ~/.codex).",
    )
    parser.add_argument(
        "--symlink",
        action="store_true",
        help="Symlink the bundle instead of copying it.",
    )
    args = parser.parse_args()

    bundle_root = args.bundle_root.resolve()

    destination = installed_plugin_root(args.codex_home)
    install_bundle(bundle_root, destination, args.symlink)
    run_browser_preflight(destination, args.codex_home)

    config_path = args.codex_home / "config.toml"
    # Compat-first: the preflight above retargets the computer-use compat
    # plugin at this local payload; the channel id stays disabled. When no
    # compat root exists, fall back to enabling the sky-cua@local channel id.
    update_codex_config(
        config_path,
        compat_enablement=compat_plugin_targets_payload(args.codex_home, destination),
        enabled_skill_names=durable_enabled_skill_names(),
    )
    print(f"installed_path={destination}")
    print(f"config_path={config_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
