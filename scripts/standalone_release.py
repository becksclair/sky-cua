#!/usr/bin/env python3
"""Build, install, or release the standalone fixed-root sky-cua distribution."""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from collections.abc import Callable, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import _claude_config
import _opencode_config
import _plugin_bundle
import _portal_desktop_entry
import _session_accessibility_env
import _standalone_codex
import _standalone_release_command
from _codex_app_server import CodexAppServerClient
from _plugin_bundle import (
    DARWIN_ARM64,
    DARWIN_METADATA,
    RUNTIME_BINARY_BASE_NAMES,
    UNIX_RUNTIME_ENTRYPOINT_PATHS,
)
from _skill_projection import apply_skill_link_plan, plan_skill_links, validate_public_skill_payload
from _standalone_hosts import (
    _copy_tree as _copy_tree,
)
from _standalone_hosts import (
    _install_pi_mcp as _install_pi_mcp,
)
from _standalone_hosts import (
    _remove_path as _remove_path,
)
from _standalone_hosts import (
    _toml_string as _toml_string,
)
from _standalone_hosts import (
    _upsert_toml_key as _upsert_toml_key,
)
from _standalone_release_command import (
    ReleaseError,
    parse_stable_version,
)
from _standalone_topology import (
    converge_public_root,
    prepare_install_roots,
)
from _standalone_topology import (
    public_root as stable_public_root,
)

REPO_ROOT = Path(__file__).resolve().parents[1]
LINUX_TARGET = "linux-x64-glibc"
PRODUCT_VERSION = "0.12.26"
SURFACE_SKILL_MAP = {
    "desktop": "computer-use",
    "browser": "browser-use",
    "phone": "phone-use",
}
SKILL_NAMES = tuple(SURFACE_SKILL_MAP.values())
PLUGIN_NAMES = ("computer-use", "browser")
NATIVE_CODEX_BINARY = Path("/usr/lib/chatgpt/resources/codex")
NATIVE_BROWSER_PLUGIN_ROOT = _standalone_codex._native_browser_projection_module(
    REPO_ROOT
).NATIVE_BROWSER_PLUGIN_ROOT
LAUNCHER_NAMES = (
    *RUNTIME_BINARY_BASE_NAMES,
    "sky-cua-cosmic-helper",
    "sky-cua-input-helper",
    "node_repl",
)
Runner = Callable[..., subprocess.CompletedProcess[str]]


def _run(command: Sequence[str], *, cwd: Path = REPO_ROOT) -> None:
    print(f"+ {' '.join(command)}")
    subprocess.run(command, cwd=cwd, check=True, text=True)


def _copy_file(source: Path, destination: Path, *, executable: bool = False) -> None:
    if source.is_symlink() or not source.is_file():
        raise FileNotFoundError(f"required file is missing: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, destination)
    if executable:
        destination.chmod(destination.stat().st_mode | 0o111)


standalone_target = _plugin_bundle.cua_node_target


INSTALL_SCRIPTS = (
    "standalone_release.py",
    "_standalone_release_command.py",
    "_codex_app_server.py",
    "_standalone_codex.py",
    "_standalone_hosts.py",
    "_opencode_config.py",
    "_claude_config.py",
    "_plugin_bundle.py",
    "_portal_desktop_entry.py",
    "_session_accessibility_env.py",
    "_skill_projection.py",
    "_standalone_topology.py",
)


DARWIN_EXECUTABLES = (
    *UNIX_RUNTIME_ENTRYPOINT_PATHS,
    *_plugin_bundle.platform_runtime_binary_paths(DARWIN_ARM64),
)


def _validate_cua_node(root: Path, target: str) -> None:
    root = root.resolve()
    path = root / "manifest.json"
    if path.is_symlink() or not path.is_file():
        raise FileNotFoundError(f"missing cua-node component for {target}: {path}")
    metadata = json.loads(path.read_bytes())
    if metadata.get("runtime_name") != "cua_node" or metadata.get("target") != target:
        raise ValueError(
            f"incompatible cua-node component: expected {target}, got {metadata.get('target')}"
        )
    required = {
        "bin/node",
        "bin/node_repl",
        "lib/node_repl/cli.js",
        "lib/node_modules/@heliasar/browser-use/package.json",
        "lib/node_modules/@heliasar/browser-use/build/browser-client.mjs",
        "sbom.cdx.json",
        "share/locks/runtime-lock.json",
        "share/locks/native-assets.lock.json",
    }
    if target == DARWIN_ARM64:
        required.update(
            (
                "lib/node_modules/@heliasar/sky-cua/package.json",
                "lib/node_modules/@heliasar/sky-cua/dist/index.js",
            )
        )

    def verify_file(entry: dict[str, str]) -> tuple[str, str]:
        relative = entry["path"]
        file = root / relative
        if not file.resolve().is_relative_to(root) or file.is_symlink() or not file.is_file():
            raise ValueError(f"missing cua-node file for {target}: {relative}")
        with file.open("rb") as source:
            if hashlib.file_digest(source, "sha256").hexdigest() != entry["sha256"]:
                raise ValueError(f"cua-node checksum mismatch for {target}: {relative}")
        return relative, entry["sha256"]

    with ThreadPoolExecutor(max_workers=8) as pool:
        checksums = dict(pool.map(verify_file, metadata["checksums"]["files"]))
    required.difference_update(checksums)
    if required:
        raise ValueError(f"incomplete cua-node manifest for {target}: {sorted(required)}")
    for name in ("node", "node_repl"):
        binary = root / "bin" / name
        with binary.open("rb") as source:
            header = source.read(32)
        compatible = len(header) == 32 and (
            struct.unpack_from("<II4xI", header) == (0xFEEDFACF, 0x0100000C, 2)
            if target == DARWIN_ARM64
            else header[:6] == b"\x7fELF\x02\x01" and header[18:20] == b"\x3e\0"
        )
        if not compatible or not os.access(binary, os.X_OK):
            raise ValueError(f"expected executable cua-node {target} binary: {binary}")

    for name in ("runtime-lock.json", "native-assets.lock.json"):
        lock = json.loads((root / "share/locks" / name).read_bytes())
        audit = lock.get("native_dependency_audit", {})
        if (
            lock.get("target") != target
            or not audit.get("files")
            or audit.get("status") != "passed"
        ):
            raise ValueError(f"missing or incompatible cua-node audit for {target}: {name}")
        for native in audit["files"]:
            if checksums.get(native["path"]) != native["sha256"]:
                raise ValueError(f"missing or incompatible cua-node native file: {native['path']}")


def _desktop_manifest(root: Path) -> dict[str, object]:
    _plugin_bundle.validate_darwin_runtime(root / "bin/runtimes" / DARWIN_ARM64)
    hashes = {}
    for relative in (
        *DARWIN_EXECUTABLES,
        *DARWIN_METADATA,
        Path("browser/browser-client.mjs"),
        Path("manifest.json"),
        Path("skills/computer-use/SKILL.md"),
        Path("skills/browser-use/SKILL.md"),
    ):
        path = root / relative
        if (
            path.is_symlink()
            or not path.is_file()
            or (relative in DARWIN_EXECUTABLES and not os.access(path, os.X_OK))
        ):
            raise ValueError(f"missing or non-executable desktop runtime: {path}")
        with path.open("rb") as binary:
            hashes[relative.as_posix()] = hashlib.file_digest(binary, "sha256").hexdigest()
    return {
        "schema_version": 1,
        "product": "sky-cua",
        "version": PRODUCT_VERSION,
        "target": DARWIN_ARM64,
        "paths": {
            "computer_use": "bin/sky-cua-client",
            "service": "bin/sky-cua-service",
            "overlay_host": "bin/sky-cua-overlay-host",
            "node": "bin/node",
            "node_repl": "bin/node_repl",
            "skills": "skills",
            "browser_client": "browser/browser-client.mjs",
        },
        "sha256": hashes,
    }


def _linux_manifest() -> dict[str, object]:
    return {
        "schema_version": 1,
        "product": "sky-cua",
        "version": PRODUCT_VERSION,
        "target": LINUX_TARGET,
        "paths": {
            "computer_use": "bin/sky-cua-client",
            "service": "bin/sky-cua-service",
            "node": "bin/node",
            "node_repl": "bin/node_repl",
            "browser_client": "browser/browser-client.mjs",
            "browser_enhancements": "browser/sky-enhancements.mjs",
            "codex_marketplace": "codex/openai-bundled/.agents/plugins/marketplace.json",
            "skills": "skills",
            "documentation": "docs",
        },
    }


def _stage_installer(payload_root: Path) -> None:
    _copy_file(REPO_ROOT / "install.py", payload_root / "install.py", executable=True)
    resource = "resources/_native_browser_projection.py"
    _copy_file(REPO_ROOT / resource, payload_root / resource)
    for name in INSTALL_SCRIPTS:
        source = Path(__file__) if name == "standalone_release.py" else REPO_ROOT / "scripts" / name
        _copy_file(
            source, payload_root / "scripts" / name, executable=name == "standalone_release.py"
        )
    value = (
        _desktop_manifest(payload_root)
        if standalone_target() == DARWIN_ARM64
        else _linux_manifest()
    )
    (payload_root / "RELEASE.json").write_text(
        json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )


def assemble_payload(
    payload_root: Path, *, core_root: Path, cua_node_root: Path | None = None
) -> None:
    """Stage the native desktop core and any platform-specific integrations."""
    target = standalone_target()
    if cua_node_root is None:
        raise ValueError(f"the {target} standalone build requires cua-node")
    _validate_cua_node(cua_node_root, target)
    _remove_path(payload_root)
    if target == DARWIN_ARM64:
        for relative in DARWIN_EXECUTABLES:
            _copy_file(core_root / relative, payload_root / relative, executable=True)
        for relative in DARWIN_METADATA:
            _copy_file(core_root / relative, payload_root / relative)
        _copy_file(
            core_root / "browser/browser-client.mjs", payload_root / "browser/browser-client.mjs"
        )
        for directory in (
            "resources/app-instructions",
            "skills/computer-use",
            "skills/browser-use",
        ):
            _copy_tree(core_root / directory, payload_root / directory)
    else:
        _assemble_linux(payload_root, core_root)
    for name in ("bin", "lib", "share", "licenses"):
        _copy_tree(cua_node_root / name, payload_root / name)
    for name in ("manifest.json", "sbom.cdx.json"):
        _copy_file(cua_node_root / name, payload_root / name)
    _stage_installer(payload_root)
    validate_payload(payload_root)


def _assemble_linux(payload_root: Path, core_root: Path) -> None:
    _copy_tree(core_root, payload_root)
    _remove_path(payload_root / "docs")
    _remove_path(payload_root / "resources/release")
    _remove_path(payload_root / "resources/model-documentation")

    browser_build = REPO_ROOT / "packages/browser-use/build"
    _copy_file(browser_build / "browser-client.mjs", payload_root / "browser/browser-client.mjs")
    _copy_file(
        browser_build / "sky-enhancements.mjs", payload_root / "browser/sky-enhancements.mjs"
    )
    _copy_tree(
        REPO_ROOT / "resources/sky-browser-enhancements",
        payload_root / "resources/sky-browser-enhancements",
    )
    compat = REPO_ROOT / "resources/codex-compat/openai-bundled"
    _copy_tree(compat, payload_root / "codex/openai-bundled")
    _copy_tree(REPO_ROOT / "skills", payload_root / "skills")
    for skill_name in SKILL_NAMES:
        _copy_tree(
            REPO_ROOT / "skills" / skill_name,
            payload_root / "codex/openai-bundled/plugins/computer-use/skills" / skill_name,
        )
    _copy_tree(REPO_ROOT / "out/components/model-documentation", payload_root / "docs")


def validate_payload(payload_root: Path) -> None:
    manifest = json.loads((payload_root / "RELEASE.json").read_text(encoding="utf-8"))
    target = standalone_target()
    if manifest.get("schema_version") != 1 or manifest.get("target") != target:
        raise ValueError(
            f"standalone RELEASE.json is incompatible: expected {target}, got {manifest.get('target')}"
        )
    retired_paths = (
        "resources/release",
        "resources/model-documentation",
        "resources/chrome-extension",
        "browser/extension",
        "browser/native-host",
    )
    retained = [relative for relative in retired_paths if (payload_root / relative).exists()]
    if retained:
        raise ValueError(f"standalone payload contains retired producer contracts: {retained}")
    _validate_cua_node(payload_root, target)
    common = (
        "install.py",
        *(f"scripts/{name}" for name in INSTALL_SCRIPTS),
        "resources/_native_browser_projection.py",
        "skills/computer-use/SKILL.md",
    )
    if target == DARWIN_ARM64:
        if manifest != _desktop_manifest(payload_root):
            raise ValueError("darwin-arm64 desktop payload does not match RELEASE.json")
        for relative in (
            *common,
            "resources/app-instructions/index.json",
            "skills/browser-use/SKILL.md",
        ):
            if not (payload_root / relative).is_file():
                raise FileNotFoundError(f"standalone payload is incomplete: {relative}")
        return
    if manifest != _linux_manifest():
        raise ValueError("Linux payload does not match RELEASE.json")
    executables = (
        *UNIX_RUNTIME_ENTRYPOINT_PATHS,
        *_plugin_bundle.platform_runtime_binary_paths(_plugin_bundle.LINUX_X64),
    )
    for relative in executables:
        path = payload_root / relative
        if not path.is_file():
            raise FileNotFoundError(f"standalone payload is incomplete: {relative}")
        if path.is_symlink() or not os.access(path, os.X_OK):
            raise ValueError(f"expected executable Linux runtime: {relative}")

    required = (
        *common,
        "browser/browser-client.mjs",
        "browser/sky-enhancements.mjs",
        "resources/sky-browser-enhancements/SKILL.md",
        "codex/openai-bundled/.agents/plugins/marketplace.json",
        "codex/openai-bundled/plugins/computer-use/.codex-plugin/plugin.json",
        "codex/openai-bundled/plugins/computer-use/assets/app-icon.png",
        "codex/openai-bundled/plugins/computer-use/.mcp.json",
        "codex/openai-bundled/plugins/browser/.codex-plugin/plugin.json",
        "codex/openai-bundled/plugins/browser/assets/browser.png",
        "codex/openai-bundled/plugins/browser/assets/composer-icon.png",
        "codex/openai-bundled/plugins/browser/.mcp.json",
        "codex/openai-bundled/plugins/browser/scripts/browser-client.mjs",
        "codex/openai-bundled/plugins/browser/skills/control-in-app-browser/SKILL.md",
        "skills/browser-use/SKILL.md",
        "skills/phone-use/SKILL.md",
        "resources/pi/sky-cua-image-capability.ts",
        "docs/README.md",
        "docs/inventories/api-inventory.json",
        "docs/inventories/capability-inventory.json",
        "docs/inventories/example-inventory.json",
        "docs/inventories/routing-inventory.json",
    )
    required += tuple(
        f"codex/openai-bundled/plugins/computer-use/skills/{name}/SKILL.md" for name in SKILL_NAMES
    )
    missing = [relative for relative in required if not (payload_root / relative).is_file()]
    if missing:
        raise FileNotFoundError(f"standalone payload is incomplete: {missing}")
    marketplace_root = payload_root / "codex/openai-bundled"
    marketplace = json.loads(
        (marketplace_root / ".agents/plugins/marketplace.json").read_text(encoding="utf-8")
    )
    plugins = marketplace.get("plugins")
    if not isinstance(plugins, list) or [
        plugin.get("name") for plugin in plugins if isinstance(plugin, dict)
    ] != list(PLUGIN_NAMES):
        raise ValueError(f"standalone Codex marketplace must expose exactly {list(PLUGIN_NAMES)}")
    for plugin_name, plugin in zip(PLUGIN_NAMES, plugins, strict=True):
        if not isinstance(plugin, dict):
            raise ValueError(f"standalone Codex plugin {plugin_name} metadata must be an object")
        expected_path = f"./plugins/{plugin_name}"
        source = plugin.get("source")
        if not isinstance(source, dict) or source != {
            "source": "local",
            "path": expected_path,
        }:
            raise ValueError(f"standalone Codex plugin {plugin_name} must use {expected_path}")
        plugin_root = marketplace_root / "plugins" / plugin_name
        plugin_manifest = json.loads(
            (plugin_root / ".codex-plugin/plugin.json").read_text(encoding="utf-8")
        )
        if plugin_manifest.get("name") != plugin_name:
            raise ValueError(f"standalone Codex plugin manifest name does not match {plugin_name}")
        if plugin_name == "computer-use":
            interface = plugin_manifest.get("interface")
            if not isinstance(interface, dict) or interface.get("logo") != "./assets/app-icon.png":
                raise ValueError("standalone Computer Use plugin must reference its packaged icon")
        if plugin_name == "browser":
            interface = plugin_manifest.get("interface")
            if not isinstance(interface, dict) or (
                interface.get("composerIcon") != "./assets/composer-icon.png"
                or interface.get("logo") != "./assets/browser.png"
            ):
                raise ValueError("standalone Browser plugin must reference its packaged icons")
    plugin_dirs = sorted(
        path.name
        for path in (marketplace_root / "plugins").iterdir()
        if path.is_dir() and not path.is_symlink()
    )
    if plugin_dirs != sorted(PLUGIN_NAMES):
        raise ValueError(
            f"standalone Codex plugin tree must contain exactly {sorted(PLUGIN_NAMES)}"
        )
    forbidden = ("releases", "current", "activation-receipt.json", "promotion-journal.json")
    present = [name for name in forbidden if (payload_root / name).exists()]
    if present:
        raise ValueError(f"standalone payload contains generation state: {present}")
    forbidden_contract_terms = (
        "".join(("NODE_REPL_TRUSTED_", "BROWSER_CLIENT_SHA256S")),
        "".join(("trusted_browser_", "client_sha256s")),
        "".join(("resolve", "-active")),
    )
    contract_roots = [payload_root / "docs", payload_root / "codex", payload_root / "scripts"]
    contract_files = [payload_root / "RELEASE.json"]
    for root in contract_roots:
        contract_files.extend(path for path in root.rglob("*") if path.is_file())
    for path in contract_files:
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        matches = [term for term in forbidden_contract_terms if term in text]
        if matches:
            raise ValueError(
                f"standalone payload contains retired contract terms in {path}: {matches}"
            )


def _archive_payload(payload_root: Path, archive_path: Path) -> None:
    archive_path.parent.mkdir(parents=True, exist_ok=True)
    temporary = archive_path.with_name(f".{archive_path.name}.tmp-{os.getpid()}")
    _remove_path(temporary)
    try:
        pigz = shutil.which("pigz")
        if pigz is None:
            # Like pigz -n, leave the file name and build time out of the header.
            with (
                temporary.open("wb") as output,
                gzip.GzipFile(
                    filename="", mode="wb", compresslevel=6, fileobj=output, mtime=0
                ) as compressor,
                tarfile.open(fileobj=compressor, mode="w|", format=tarfile.PAX_FORMAT) as archive,
            ):
                archive.add(payload_root, arcname=payload_root.name)
        else:
            command = [pigz, "-n", "-6"]
            with (
                temporary.open("wb") as output,
                subprocess.Popen(command, stdin=subprocess.PIPE, stdout=output) as process,
            ):
                assert process.stdin is not None
                with (
                    process.stdin,
                    tarfile.open(
                        fileobj=process.stdin, mode="w|", format=tarfile.PAX_FORMAT
                    ) as archive,
                ):
                    archive.add(payload_root, arcname=payload_root.name)
                if process.wait():
                    raise subprocess.CalledProcessError(process.returncode, command)
        os.replace(temporary, archive_path)
    finally:
        temporary.unlink(missing_ok=True)


def _stage_companion() -> None:
    # Checkout-only build step; the installed payload ships without _companion.
    from _companion import build_and_stage_companion, print_companion_build_outcome

    print_companion_build_outcome(build_and_stage_companion())


def build_payload(
    output_root: Path,
    *,
    create_archive: bool,
    portable_x86_64_v3: bool,
    runner: Callable[[Sequence[str]], None] = _run,
    stage_companion: Callable[[], None] = _stage_companion,
) -> tuple[Path, Path | None]:
    """Own every generated input, assemble one payload, and optionally archive it."""
    output_root = output_root.expanduser().resolve()
    output_root.mkdir(parents=True, exist_ok=True)
    target = standalone_target()
    core = output_root / "plugin/sky-cua"
    cua_node = REPO_ROOT / f"out/components/cua-node-{target}"
    workspaces = ("runtime/cua-node", "packages/browser-use", "packages/sky-cua-js")
    with ThreadPoolExecutor(max_workers=3) as pool:
        installs = [
            pool.submit(
                runner, ("bun", "install", "--frozen-lockfile", f"--cwd={REPO_ROOT / workspace}")
            )
            for workspace in workspaces
        ]
        for install in installs:
            install.result()
    if target == LINUX_TARGET:
        runner(
            (
                sys.executable,
                str(REPO_ROOT / "scripts/build_model_documentation.py"),
                "--output",
                str(REPO_ROOT / "out/components/model-documentation"),
            )
        )
    plugin = (sys.executable, str(REPO_ROOT / "scripts/build_plugin.py"))
    flags = ("--portable-x86-64-v3",) if portable_x86_64_v3 and target == LINUX_TARGET else ()
    # Both staging and Node assembly build the canonical browser client.
    # Only the Rust build can run concurrently with assembly.
    with ThreadPoolExecutor(max_workers=1) as pool:
        binaries = pool.submit(runner, (*plugin, "--binaries-only", *flags))
        runner(
            (
                sys.executable,
                str(REPO_ROOT / "scripts/assemble_cua_node.py"),
                "--target",
                target,
                "--output-root",
                str(cua_node),
                "--allow-development-dirty",
                "--json",
            )
        )
        binaries.result()
    if target == LINUX_TARGET:
        # build_plugin.py bundles whatever companion APK is staged; rebuild it first
        # when its sources are newer so a release never ships a stale APK.
        stage_companion()
    runner(
        (
            *plugin,
            "--browser-runtime-mode",
            "standalone",
            "--stage-only",
            "--dist-root",
            str(core),
            *flags,
        )
    )
    payload = output_root / "standalone" / f"sky-cua-{target}"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    archive = output_root / f"{payload.name}.tar.gz" if create_archive else None
    if archive is not None:
        _archive_payload(payload, archive)
    return payload, archive


def _data_root(env: Mapping[str, str], home: Path) -> Path:
    configured = env.get("XDG_DATA_HOME", "").strip()
    return Path(configured).expanduser() if configured else home / ".local/share"


def _replace_symlink(source: Path, destination: Path) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(f".{destination.name}.tmp-{os.getpid()}")
    _remove_path(temporary)
    temporary.symlink_to(source, target_is_directory=source.is_dir())
    _remove_path(destination)
    os.replace(temporary, destination)


def _install_launchers(
    install_root: Path,
    home: Path,
    *,
    managed_install_roots: Sequence[Path] = (),
) -> tuple[Path, ...]:
    bin_root = home / ".local/bin"
    legacy_node = bin_root / "node"
    desktop_only = standalone_target() == DARWIN_ARM64
    if not desktop_only and legacy_node.is_symlink():
        try:
            legacy_target = legacy_node.resolve(strict=False)
            managed_roots = tuple(
                root.resolve(strict=False) for root in (install_root, *managed_install_roots)
            )
        except RuntimeError:
            legacy_target = None
            managed_roots = ()
        if legacy_target is not None and any(
            legacy_target.is_relative_to(root) for root in managed_roots
        ):
            legacy_node.unlink()
    targets = {
        "sky-cua-client": install_root / "bin/sky-cua-client",
        "sky-cua-service": install_root / "bin/sky-cua-service",
        "sky-cua-overlay-host": install_root / "bin/sky-cua-overlay-host",
        "sky-cua-cosmic-helper": install_root / "bin/runtimes/linux-x64/sky-cua-cosmic-helper",
        "sky-cua-input-helper": install_root / "bin/runtimes/linux-x64/sky-cua-input-helper",
        "node_repl": install_root / "bin/node_repl",
    }
    names = (*RUNTIME_BINARY_BASE_NAMES, "node_repl") if desktop_only else LAUNCHER_NAMES
    for name in names:
        target = targets[name]
        if not target.is_file():
            raise FileNotFoundError(f"launcher target is missing: {target}")
        _replace_symlink(target, bin_root / name)
    return tuple(bin_root / name for name in names)


def _durable_skill_names(home: Path, env: Mapping[str, str]) -> tuple[str, ...]:
    explicit = env.get("SKY_CUA_CONFIG_PATH")
    if explicit is not None:
        config_path = Path(explicit) if explicit else None
    else:
        xdg = env.get("XDG_CONFIG_HOME")
        config_path = (Path(xdg) if xdg else home / ".config") / "sky-cua/sky-cua.toml"
    if config_path is None or not config_path.exists():
        return SKILL_NAMES
    try:
        parsed = tomllib.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise ValueError(
            f"cannot read durable sky-cua surface policy from {config_path}: {error}"
        ) from error
    surfaces = parsed.get("surfaces", {})
    if not isinstance(surfaces, dict):
        raise ValueError(f"[surfaces] must be a TOML table in {config_path}")
    unknown_surfaces = set(surfaces) - set(SURFACE_SKILL_MAP)
    if unknown_surfaces:
        raise ValueError(
            f"unknown [surfaces] key(s) in {config_path}: {', '.join(sorted(unknown_surfaces))}"
        )
    enabled = set(SURFACE_SKILL_MAP)
    for surface in SURFACE_SKILL_MAP:
        value = surfaces.get(surface, True)
        if not isinstance(value, bool):
            raise ValueError(f"[surfaces].{surface} must be boolean in {config_path}")
        if not value:
            enabled.discard(surface)
    phone = parsed.get("phone", {})
    if phone is not None and not isinstance(phone, dict):
        raise ValueError(f"[phone] must be a TOML table in {config_path}")
    if isinstance(phone, dict) and "enabled" in phone:
        value = phone["enabled"]
        if not isinstance(value, bool):
            raise ValueError(f"[phone].enabled must be boolean in {config_path}")
        if not value:
            enabled.discard("phone")
    return tuple(skill for surface, skill in SURFACE_SKILL_MAP.items() if surface in enabled)


def _skill_projection_roots(
    home: Path,
    *,
    env: Mapping[str, str],
) -> tuple[Path, ...]:
    roots = [home / ".agents/skills"]
    if (home / ".codex").exists():
        roots.append(home / ".codex/skills")
    if (home / ".claude").exists():
        roots.append(home / ".claude/skills")
    opencode_roots = [_opencode_config._opencode_global_config_dir(env, home)]
    custom_opencode = env.get("OPENCODE_CONFIG_DIR", "").strip()
    if custom_opencode:
        opencode_roots.append(Path(custom_opencode).expanduser())
    for config_root in opencode_roots:
        if config_root.is_dir():
            roots.append(config_root / "skills")
    return tuple(dict.fromkeys(roots))


_native_browser_projection_module = _standalone_codex._native_browser_projection_module
_update_codex_config_for_bundled = _standalone_codex._update_codex_config_for_bundled


def _sync_codex_bundled_marketplace(
    install_root: Path,
    codex_home: Path,
    *,
    native_browser_root: Path | None = None,
    plugin_names: tuple[str, ...] = PLUGIN_NAMES,
) -> None:
    _standalone_codex._sync_codex_bundled_marketplace(
        install_root,
        codex_home,
        native_browser_root=NATIVE_BROWSER_PLUGIN_ROOT
        if native_browser_root is None
        else native_browser_root,
        plugin_names=plugin_names,
    )


def _install_codex_plugins(
    install_root: Path,
    *,
    home: Path | None = None,
    env: Mapping[str, str] | None = None,
    which: Callable[[str], str | None],
    enabled_skill_names: tuple[str, ...] | None = None,
    report: dict[str, object] | None = None,
) -> tuple[str, ...]:
    active_env = {} if env is None else env
    home_path = (
        Path(active_env.get("HOME", str(Path.home()))).expanduser() if home is None else home
    )
    selected = (
        _durable_skill_names(home_path, active_env)
        if enabled_skill_names is None
        else enabled_skill_names
    )
    return _standalone_codex._install_codex_plugins(
        install_root,
        home=home_path,
        env=active_env,
        which=which,
        enabled_skill_names=selected,
        native_codex_binary=NATIVE_CODEX_BINARY,
        native_browser_root=NATIVE_BROWSER_PLUGIN_ROOT,
        client_factory=CodexAppServerClient,
        product_version=PRODUCT_VERSION,
        report=report,
    )


def _preserve_darwin_files(source: Path, payload: Path, staged: Path) -> None:
    # A standalone Node component has no RELEASE.json. Check the component
    # before claiming its directories. Never overlay old executable trees.
    if (source / "manifest.json").exists() and not (source / "RELEASE.json").exists():
        _validate_cua_node(source, DARWIN_ARM64)
    else:
        validate_public_skill_payload(source / "skills", ("computer-use",))
    if (source / "skills").is_symlink():
        raise ValueError(f"refusing to follow skills symlink: {source}")
    for directory in (Path("."), Path("skills")):
        if not (source / directory).exists():
            continue
        for entry in (source / directory).iterdir():
            destination = staged / directory / entry.name
            if (payload / directory / entry.name).exists():
                continue
            if destination.exists() or destination.is_symlink():
                raise ValueError(f"conflicting user files: {entry}")
            if entry.is_dir() and not entry.is_symlink():
                shutil.copytree(entry, destination, symlinks=True)
            else:
                shutil.copy2(entry, destination, follow_symlinks=False)


def _install_darwin(
    payload: Path,
    root: Path,
    previous: Sequence[Path],
    *,
    env: Mapping[str, str] | None = None,
) -> None:
    """Validate a sibling tree before replacing the running installation."""
    with tempfile.TemporaryDirectory(dir=root.parent) as work:
        staged = Path(work) / "new"
        shutil.copytree(payload, staged)
        validate_payload(staged)
        staged_runtime = staged / "bin/runtimes" / DARWIN_ARM64
        _plugin_bundle.mark_darwin_service_installed(staged_runtime)

        checked_runtimes: set[Path] = set()
        for source in (root, *previous):
            if source.exists() and not source.is_dir():
                raise ValueError(f"refusing to replace unmanaged install root: {source}")
            existing_runtime = source / "bin/runtimes" / DARWIN_ARM64
            if existing_runtime.is_dir() and not existing_runtime.is_symlink():
                resolved_runtime = existing_runtime.resolve()
                if resolved_runtime not in checked_runtimes:
                    checked_runtimes.add(resolved_runtime)
                    _plugin_bundle.verify_darwin_upgrade_compatibility(
                        existing_runtime, staged_runtime, env=env
                    )
        for source in previous:
            if source.is_dir() and not source.is_symlink() and any(source.iterdir()):
                _preserve_darwin_files(source, payload, staged)

        backup = Path(work) / "previous"
        try:
            if root.exists() or root.is_symlink():
                root.rename(backup)
            staged.rename(root)
        except BaseException:
            # An interrupt can arrive immediately after either rename.
            if not root.exists() and (backup.exists() or backup.is_symlink()):
                backup.rename(root)
            raise


def install_payload(
    payload_root: Path,
    *,
    home: Path | None = None,
    env: Mapping[str, str] | None = None,
    which: Callable[[str], str | None] = shutil.which,
    configure_hosts: bool = True,
) -> dict[str, object]:
    """Replace the fixed install tree and update only stable external projections."""
    payload_root = payload_root.expanduser().resolve()
    validate_payload(payload_root)
    active_env = dict(os.environ if env is None else env)
    install_home = (home or Path(active_env.get("HOME", str(Path.home())))).expanduser().resolve()
    install_root = (_data_root(active_env, install_home).absolute() / "sky-cua").absolute()
    public_root = stable_public_root(install_home).absolute()
    target = standalone_target()
    desktop_only = target == DARWIN_ARM64
    skills_to_manage = ("computer-use", "browser-use") if desktop_only else SKILL_NAMES
    topology = prepare_install_roots(
        install_root,
        public_root,
        target=target,
        # Earlier Darwin archives shipped only the desktop skill.
        skill_names=("computer-use",) if desktop_only else skills_to_manage,
    )
    durable_skill_names = _durable_skill_names(install_home, active_env)
    managed_skill_roots = (
        *(root / "skills" for root in topology.stop_roots),
        REPO_ROOT / "skills",
    )
    skill_plan = plan_skill_links(
        public_root / "skills",
        _skill_projection_roots(install_home, env=active_env),
        skills_to_manage,
        tuple(name for name in durable_skill_names if name in skills_to_manage),
        managed_source_roots=managed_skill_roots,
        validation_source_root=payload_root / "skills",
    )
    install_root.parent.mkdir(parents=True, exist_ok=True)
    if desktop_only:
        for name in (*RUNTIME_BINARY_BASE_NAMES, "node_repl"):
            link = install_home / ".local/bin" / name
            if link.is_symlink() and any(
                link.resolve() == (root / "bin" / name).resolve() for root in topology.stop_roots
            ):
                continue
            if link.exists() or link.is_symlink():
                raise ValueError(f"refusing to replace unmanaged launcher: {link}")
        _install_darwin(payload_root, install_root, topology.stop_roots, env=active_env)
    else:
        _plugin_bundle.stop_unix_runtime_processes(list(topology.stop_roots))
        _remove_path(install_root)
        shutil.copytree(payload_root, install_root, symlinks=False)
        validate_payload(install_root)
    for obsolete_root in topology.obsolete_payload_roots:
        _remove_path(obsolete_root)
    converge_public_root(install_root, public_root)
    skills = apply_skill_link_plan(skill_plan)

    launchers = _install_launchers(
        public_root,
        install_home,
        managed_install_roots=topology.stop_roots,
    )
    if desktop_only:
        return {
            "install_root": str(install_root),
            "public_root": str(public_root),
            "launchers": [str(path) for path in launchers],
            "skills": [str(path) for path in skills],
        }
    portal_desktop_entry = _portal_desktop_entry.install_portal_desktop_entry(
        install_home, active_env, install_home / ".local/bin/sky-cua-service"
    )
    session_accessibility_env = _session_accessibility_env.install_session_accessibility_env(
        install_home, active_env
    )
    pi_config = _install_pi_mcp(public_root, home=install_home, env=active_env)
    opencode_report = _opencode_config.install_opencode_config(
        public_root, home=install_home, env=active_env
    )
    claude_report: dict[str, object] = {"status": "skipped"}
    plugins: tuple[str, ...] = ()
    codex_report: dict[str, object] = {"mode": "skipped"}
    if configure_hosts:
        claude_report = dict(
            _claude_config.install_claude_config(public_root, home=install_home, env=active_env)
        )
        plugins = _install_codex_plugins(
            public_root,
            home=install_home,
            env=active_env,
            which=which,
            enabled_skill_names=durable_skill_names,
            report=codex_report,
        )
    return {
        "install_root": str(install_root),
        "public_root": str(public_root),
        "launchers": [str(path) for path in launchers],
        "portal_desktop_entry": str(portal_desktop_entry),
        "session_accessibility_env": str(session_accessibility_env),
        "skills": [str(path) for path in skills],
        "pi_config": str(pi_config) if pi_config is not None else None,
        "codex_plugins": list(plugins),
        "codex_install": codex_report,
        "opencode_config": opencode_report,
        "claude_config": claude_report,
    }


def _is_checkout(root: Path) -> bool:
    return (root / ".git").exists() and (root / "scripts/build_plugin.py").is_file()


def _argparse_stable_version(value: str) -> str:
    try:
        parse_stable_version(value)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(str(exc)) from exc
    return value


def release_command(
    *,
    bump: str = "minor",
    explicit_version: str | None = None,
    runner: Runner = subprocess.run,
    repo_root: Path | None = None,
) -> int:
    """Create and atomically push a guarded standalone release commit and tag."""
    return _standalone_release_command.release_command(
        product_version=PRODUCT_VERSION,
        repo_root=REPO_ROOT if repo_root is None else repo_root,
        bump=bump,
        explicit_version=explicit_version,
        runner=runner,
    )


def build_command() -> int:
    payload, archive = build_payload(
        REPO_ROOT / "dist", create_archive=True, portable_x86_64_v3=True
    )
    assert archive is not None
    print(
        json.dumps(
            {"archive": str(archive), "payload": str(payload), "target": standalone_target()},
            sort_keys=True,
        )
    )
    return 0


def install_command() -> int:
    if _is_checkout(REPO_ROOT):
        payload, _archive = build_payload(
            REPO_ROOT / "dist", create_archive=False, portable_x86_64_v3=False
        )
        report = install_payload(payload)
    else:
        report = install_payload(REPO_ROOT)
    print(json.dumps(report, sort_keys=True))
    return 0


def _argument_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    subparsers.add_parser("build", help="build the standalone archive")
    subparsers.add_parser("install", help="build or install the standalone payload")
    release = subparsers.add_parser(
        "release",
        help="commit, tag, and push a guarded release",
        description=(
            "Verify a clean synchronized main checkout, bump the standalone version, "
            "commit it, and atomically push main plus its annotated release tag."
        ),
    )
    versions = release.add_mutually_exclusive_group()
    versions.add_argument(
        "--version",
        type=_argparse_stable_version,
        help="use an explicit increasing stable X.Y.Z version",
    )
    versions.add_argument(
        "--patch", action="store_const", const="patch", dest="bump", help="increment patch"
    )
    versions.add_argument(
        "--minor",
        action="store_const",
        const="minor",
        dest="bump",
        help="increment minor and reset patch (default)",
    )
    versions.add_argument(
        "--major",
        action="store_const",
        const="major",
        dest="bump",
        help="increment major and reset minor and patch",
    )
    release.set_defaults(bump="minor", version=None)
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = _argument_parser()
    args = parser.parse_args(argv)
    if args.command == "build":
        return build_command()
    if args.command == "install":
        return install_command()
    try:
        return release_command(bump=args.bump, explicit_version=args.version)
    except ReleaseError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
