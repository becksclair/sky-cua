#!/usr/bin/env python3
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

from _plugin_bundle import (
    DARWIN_ARM64,
    DARWIN_METADATA,
    DIST_PLUGIN_ROOT,
    REPO_ROOT,
    UNIX_RUNTIME_ENTRYPOINT_PATHS,
    bundle_entrypoint_paths,
    cua_node_target,
    current_runtime_platform,
    ensure_bundle_structure,
    ensure_executable,
    mcp_config_source,
    platform_runtime_binary_base_names,
    remove_path,
    runtime_binary_path,
    runtime_binary_source_name,
    runtime_payload_paths,
    sign_darwin_service,
)
from _portable_elf import LINUX_X64_RUNTIME_NAMES, validate_x86_64_v3_paths
from deploy_freshness import STAMP_SUFFIX, write_build_stamp

BUNDLE_SOURCE_PATHS = [
    Path(".claude-plugin"),
    Path(".codex-plugin"),
    Path(".app.json"),
    Path("assets"),
    Path("hooks"),
    Path("resources"),
    Path("skills"),
    Path("docs"),
    Path("README.md"),
]

DARWIN_BUNDLE_SOURCES = [
    Path(".claude-plugin"),
    Path(".codex-plugin"),
    Path(".mcp.json"),
    Path("assets"),
    Path("resources/app-instructions"),
    Path("skills/computer-use"),
    Path("skills/browser-use"),
    *UNIX_RUNTIME_ENTRYPOINT_PATHS,
]

CANONICAL_BROWSER_CLIENT = Path("packages/browser-use/build/browser-client.mjs")
WORKTREE_BUNDLE_FILES = (
    Path(".claude-plugin") / "plugin.json",
    Path(".claude-plugin") / "marketplace.json",
    Path("resources") / "browser_preflight.py",
    Path("resources") / "_native_browser_projection.py",
    Path("resources") / "sky-browser-enhancements" / "SKILL.md",
    Path("resources") / "systemd" / "sky-cua-input-helper.service",
    Path("docs") / "operations" / "isolated-daemon-smokes.md",
    Path("docs") / "operations" / "plugin-release.md",
    Path("docs") / "operations" / "testing-vm-desktop-smokes.md",
    Path("docs") / "features" / "phone-use.md",
    Path("docs") / "runtime" / "phone-companion-protocol.md",
)
WORKTREE_BUNDLE_DIRS = (
    Path("resources") / "cosmic",
    Path("resources") / "kwin",
    Path("resources") / "pi",
    Path("skills") / "computer-use",
    Path("skills") / "browser-use",
    Path("skills") / "phone-use",
)
RETIRED_BUNDLE_SOURCE_PREFIXES = (
    Path("skills") / "computer-use-workflows",
    Path("skills") / "sky-cua-isolated-daemon",
    Path("skills") / "sky-cua-plugin-release",
    Path("resources") / "kwin" / "effects" / "sky-cua-agent-cursor" / "metadata.json",
    Path("resources") / "kwin" / "effects" / "sky-cua-agent-cursor" / "qml",
)

# The phone companion APK and its identity metadata are built by a separate
# Android lane and may not exist yet. They are bundled conditionally (present →
# staged, absent → skipped with a logged note) and are never part of the
# hard-required bundle structure, so `phone-use` packaging does not block on the
# Android toolchain. The metadata sidecar carries the package id, version, APK
# SHA-256, and signing certificate fingerprint that `phone_connect` verifies.
COMPANION_APK_DIR = Path("resources") / "android"
COMPANION_APK_FILE = COMPANION_APK_DIR / "phone-companion.apk"
COMPANION_APK_METADATA_FILE = COMPANION_APK_DIR / "phone-companion.json"

# Command line --config overrides both ~/.cargo/config.toml and
# CARGO_PROFILE_RELEASE_* environment variables.
RELEASE_PROFILE_OVERRIDES = (
    ("profile.release.opt-level", "3"),
    ("profile.release.lto", '"thin"'),
    ("profile.release.codegen-units", "16"),
    ("profile.release.panic", '"unwind"'),
    ("profile.release.debug", "1"),
    ("profile.release.strip", '"none"'),
)
DARWIN_BASELINE_CPU = "apple-m1"
DARWIN_RUSTFLAGS = f"-Ctarget-cpu={DARWIN_BASELINE_CPU}"
# Recorded in the build command and provenance; release_cargo_env's RUSTFLAGS
# is what overrides developer target rustflags because RUSTFLAGS outranks it.
DARWIN_RUSTFLAGS_CONFIG = f'target.aarch64-apple-darwin.rustflags=["{DARWIN_RUSTFLAGS}"]'


def release_profile_config_args() -> list[str]:
    return [
        item for key, value in RELEASE_PROFILE_OVERRIDES for item in ("--config", f"{key}={value}")
    ]


CARGO_BUILD_PACKAGES = platform_runtime_binary_base_names(current_runtime_platform())


def cargo_build_command(platform_id: str | None = None) -> list[str]:
    platform_id = current_runtime_platform() if platform_id is None else platform_id
    command = [
        "cargo",
        "build",
        "--release",
        *release_profile_config_args(),
    ]
    if platform_id == DARWIN_ARM64:
        command.extend(("--config", DARWIN_RUSTFLAGS_CONFIG))
    command.extend(
        item
        for package in platform_runtime_binary_base_names(platform_id)
        for item in ("--package", package)
    )
    return command


CARGO_BUILD_COMMAND = cargo_build_command()

RELEASE_CORE_INPUT_PROVENANCE = Path("resources") / "release" / "CORE_BUILD_INPUTS.json"
PORTABLE_X86_64_V3_TARGET_DIR_NAME = "portable-x86-64-v3"
PORTABLE_X86_64_V3_C_FLAGS = "-march=x86-64-v3"
PORTABLE_X86_64_V3_NATIVE_FLAG_ENV = (
    "HOST_CFLAGS",
    "HOST_CXXFLAGS",
    "TARGET_CFLAGS",
    "TARGET_CXXFLAGS",
    "CFLAGS_x86_64-unknown-linux-gnu",
    "CXXFLAGS_x86_64-unknown-linux-gnu",
    "CFLAGS_x86_64_unknown_linux_gnu",
    "CXXFLAGS_x86_64_unknown_linux_gnu",
)


def release_cargo_env(platform_id: str | None = None) -> dict[str, str]:
    env = os.environ.copy()
    if platform_id is None and sys.platform == "darwin":
        platform_id = current_runtime_platform()
    if platform_id == DARWIN_ARM64:
        # RUSTFLAGS outranks target rustflags in Cargo configuration, while
        # CARGO_ENCODED_RUSTFLAGS outranks RUSTFLAGS.
        env.pop("CARGO_ENCODED_RUSTFLAGS", None)
        env["RUSTFLAGS"] = DARWIN_RUSTFLAGS
    return env


def run_cargo_build(env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        CARGO_BUILD_COMMAND,
        cwd=REPO_ROOT,
        check=False,
        env=release_cargo_env() if env is None else env,
        text=True,
        capture_output=True,
    )


def emit_cargo_output(result: subprocess.CompletedProcess[str]) -> None:
    if result.stdout:
        print(result.stdout, end="")
    if result.stderr:
        print(result.stderr, end="", file=sys.stderr)


def is_windows_sccache_shim_failure(result: subprocess.CompletedProcess[str]) -> bool:
    output = f"{result.stdout}\n{result.stderr}".lower()
    return (
        sys.platform == "win32"
        and result.returncode != 0
        and "sccache" in output
        and "could not create process" in output
    )


def cargo_env_without_rustc_wrappers() -> dict[str, str]:
    env = release_cargo_env()
    env["RUSTC_WRAPPER"] = ""
    env["RUSTC_WORKSPACE_WRAPPER"] = ""
    return env


def cargo_target_root() -> Path:
    configured = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if not configured:
        return REPO_ROOT / "target"
    path = Path(configured).expanduser()
    return path if path.is_absolute() else REPO_ROOT / path


def release_client_binary_path() -> Path:
    return (
        cargo_target_root()
        / "release"
        / runtime_binary_source_name(current_runtime_platform(), "sky-cua-client")
    )


def portable_x86_64_v3_target_root() -> Path:
    """Return an isolated portable target beneath the caller's durable Cargo root."""
    base = cargo_target_root()
    if base.name == PORTABLE_X86_64_V3_TARGET_DIR_NAME:
        return base
    return base / PORTABLE_X86_64_V3_TARGET_DIR_NAME


def configure_portable_x86_64_v3_build() -> None:
    """Own the deterministic portable Linux x64 build environment."""
    if sys.platform != "linux" or current_runtime_platform() != "linux-x64":
        raise ValueError("--portable-x86-64-v3 is only valid for Linux x64 builds")
    os.environ["CARGO_TARGET_DIR"] = str(portable_x86_64_v3_target_root())
    os.environ["RUSTFLAGS"] = "-Ctarget-cpu=x86-64-v3"
    os.environ.pop("CARGO_ENCODED_RUSTFLAGS", None)
    os.environ.pop("CARGO_BUILD_RUSTFLAGS", None)
    for key in PORTABLE_X86_64_V3_NATIVE_FLAG_ENV:
        os.environ.pop(key, None)
    os.environ["CFLAGS"] = PORTABLE_X86_64_V3_C_FLAGS
    os.environ["CXXFLAGS"] = PORTABLE_X86_64_V3_C_FLAGS


def build_release_binaries(*, validate_portable_x86_64_v3: bool = False) -> None:
    result = run_cargo_build()
    if result.returncode == 0:
        emit_cargo_output(result)
        if validate_portable_x86_64_v3 and current_runtime_platform() == "linux-x64":
            validate_x86_64_v3_paths(
                [cargo_target_root() / "release" / name for name in LINUX_X64_RUNTIME_NAMES]
            )
        write_build_stamp(release_client_binary_path())
        return

    if is_windows_sccache_shim_failure(result):
        print(
            "cargo build failed through the Windows sccache shim; retrying without RUSTC_WRAPPER.",
            file=sys.stderr,
        )
        retry = run_cargo_build(env=cargo_env_without_rustc_wrappers())
        if retry.returncode == 0:
            emit_cargo_output(retry)
            if validate_portable_x86_64_v3 and current_runtime_platform() == "linux-x64":
                validate_x86_64_v3_paths(
                    [cargo_target_root() / "release" / name for name in LINUX_X64_RUNTIME_NAMES]
                )
            write_build_stamp(release_client_binary_path())
            return
        emit_cargo_output(result)
        emit_cargo_output(retry)
        retry.check_returncode()

    emit_cargo_output(result)
    result.check_returncode()


def copy_build_stamp_sidecar(source: Path, destination: Path) -> None:
    source_stamp = source.with_name(source.name + STAMP_SUFFIX)
    destination_stamp = destination.with_name(destination.name + STAMP_SUFFIX)
    if not source_stamp.exists():
        remove_path(destination_stamp)
        return
    destination_stamp.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source_stamp, destination_stamp)


def tracked_bundle_files(source_paths: list[Path] | None = None) -> list[Path]:
    paths = source_paths if source_paths is not None else BUNDLE_SOURCE_PATHS
    try:
        result = subprocess.run(
            ["git", "ls-files", "-z", "--", *[str(path) for path in paths]],
            cwd=REPO_ROOT,
            check=True,
            capture_output=True,
        )
    except (FileNotFoundError, subprocess.CalledProcessError):
        return worktree_bundle_files(paths)
    tracked = [
        Path(part.decode("utf-8", errors="replace")) for part in result.stdout.split(b"\0") if part
    ]
    # ``git ls-files`` includes paths deleted from the worktree. Development
    # builds intentionally stage the current worktree, so an in-scope deletion
    # must not be resurrected as a missing required input. A file disappearing
    # after this snapshot is still caught by ``copy_tracked_bundle_sources``.
    return [path for path in tracked if (REPO_ROOT / path).exists()]


_WORKTREE_BUNDLE_EXCLUDED_SUFFIXES = (".pyc", ".pyo")


def is_bundleable_worktree_file(relative_path: Path) -> bool:
    """Mirror the omissions ``git ls-files`` applies when the index is present.

    The no-git fallback walks the worktree directly, so it must reproduce the
    gitignored exclusions the git path gets for free; otherwise the two builds
    diverge. Python bytecode caches and the phone companion APK directory are
    gitignored. The APK and its metadata sidecar are staged separately and
    conditionally by ``copy_companion_apk_if_present`` and must not also leak
    into the generic worktree bundle (which would double-stage them and bypass
    that dedicated stager's contract).
    """
    if "__pycache__" in relative_path.parts:
        return False
    if relative_path.suffix in _WORKTREE_BUNDLE_EXCLUDED_SUFFIXES:
        return False
    return not relative_path.is_relative_to(COMPANION_APK_DIR)


def worktree_bundle_files(source_paths: list[Path]) -> list[Path]:
    files: list[Path] = []
    for relative_path in source_paths:
        source = REPO_ROOT / relative_path
        if source.is_file():
            if is_bundleable_worktree_file(relative_path):
                files.append(relative_path)
            continue
        if not source.is_dir():
            continue
        for child in source.rglob("*"):
            if child.is_file():
                child_relative = child.relative_to(REPO_ROOT)
                if is_bundleable_worktree_file(child_relative):
                    files.append(child_relative)
    return sorted(files)


def copy_tracked_bundle_sources(temp_root: Path, source_paths: list[Path] | None = None) -> None:
    for relative_path in tracked_bundle_files(source_paths):
        source = REPO_ROOT / relative_path
        if not source.exists():
            if any(
                relative_path.is_relative_to(prefix) for prefix in RETIRED_BUNDLE_SOURCE_PREFIXES
            ):
                continue
            raise FileNotFoundError(f"tracked bundle source is missing: {source}")
        destination = temp_root / relative_path
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)


def copy_commit_bundle_sources(
    temp_root: Path,
    producer_commit: str,
    *,
    source_paths: list[Path] | None = None,
) -> None:
    """Materialize regular bundle sources from an exact Git commit.

    Complete releases must not read ignored worktree entries or follow a
    worktree symlink while claiming that their core came from a clean commit.
    Git archive provides the committed bytes directly. The explicit member
    validation keeps a tracked symlink, hard link, or special entry from being
    dereferenced during extraction.
    """
    requested = source_paths or [*BUNDLE_SOURCE_PATHS, Path(".mcp.json"), Path("bin")]
    existing: list[Path] = []
    for relative_path in requested:
        probe = subprocess.run(
            ["git", "cat-file", "-e", f"{producer_commit}:{relative_path.as_posix()}"],
            cwd=REPO_ROOT,
            check=False,
            capture_output=True,
        )
        if probe.returncode == 0:
            existing.append(relative_path)
    if not existing:
        raise ValueError("producer commit contains no bundle sources")

    archive = subprocess.run(
        [
            "git",
            "archive",
            "--format=tar",
            producer_commit,
            "--",
            *[path.as_posix() for path in existing],
        ],
        cwd=REPO_ROOT,
        check=True,
        capture_output=True,
    ).stdout
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:") as bundle:
        for member in bundle.getmembers():
            relative = Path(member.name)
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError(f"producer archive contains an unsafe path: {member.name}")
            destination = temp_root / relative
            if member.isdir():
                destination.mkdir(parents=True, exist_ok=True)
                continue
            if not member.isfile():
                raise ValueError(f"producer archive contains a non-regular entry: {member.name}")
            source = bundle.extractfile(member)
            if source is None:
                raise ValueError(f"producer archive member has no bytes: {member.name}")
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(source.read())
            destination.chmod(member.mode & 0o777)


def write_release_core_input_provenance(temp_root: Path, producer_commit: str) -> None:
    destination = temp_root / RELEASE_CORE_INPUT_PROVENANCE
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "producer_commit": producer_commit,
                "source": {"kind": "git-archive", "commit": producer_commit},
                "build_outputs": {
                    "kind": "cargo-release-from-clean-producer-checkout",
                    "command": CARGO_BUILD_COMMAND,
                },
                "external_inputs": [],
                "excluded_inputs": [
                    "optional-android-companion",
                    "preexisting-plugin-runtime-fallbacks",
                    "ignored-worktree-overrides",
                ],
            },
            indent=2,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )


def copy_worktree_bundle_files(temp_root: Path) -> None:
    for relative_path in WORKTREE_BUNDLE_FILES:
        source = REPO_ROOT / relative_path
        if not source.exists():
            continue
        destination = temp_root / relative_path
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)


def copy_worktree_bundle_dirs(temp_root: Path) -> None:
    for relative_path in WORKTREE_BUNDLE_DIRS:
        source = REPO_ROOT / relative_path
        if not source.exists():
            continue
        destination = temp_root / relative_path
        if destination.exists():
            shutil.rmtree(destination)
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(source, destination)


def copy_companion_apk_if_present(temp_root: Path) -> None:
    """Stage the phone companion APK and its identity metadata when present.

    The APK and `phone-companion.json` sidecar are produced by the separate
    Android build lane and are optional packaging inputs. When the APK is
    missing the bundle is still valid (ADB baseline phone-use needs no
    companion), so this skips with a logged note instead of failing. The
    metadata sidecar is staged whenever it exists so the host can verify the
    installed package signature/hash against packaged expectations.
    """
    source_apk = REPO_ROOT / COMPANION_APK_FILE
    if not source_apk.exists():
        print(
            f"note: phone companion APK not found at {source_apk}; "
            "skipping companion bundling (ADB baseline phone-use is unaffected)",
            file=sys.stderr,
        )
        return

    destination_dir = temp_root / COMPANION_APK_DIR
    destination_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source_apk, temp_root / COMPANION_APK_FILE)
    print(f"Staged phone companion APK from {source_apk}.")

    source_metadata = REPO_ROOT / COMPANION_APK_METADATA_FILE
    if source_metadata.exists():
        shutil.copy2(source_metadata, temp_root / COMPANION_APK_METADATA_FILE)
        print(f"Staged phone companion metadata from {source_metadata}.")
    else:
        print(
            f"note: phone companion metadata not found at {source_metadata}; "
            "staging APK without packaged identity sidecar",
            file=sys.stderr,
        )


def build_canonical_browser_client() -> Path:
    package_root = REPO_ROOT / "packages" / "browser-use"
    subprocess.run(["bun", "run", "build"], cwd=package_root, check=True)
    client = REPO_ROOT / CANONICAL_BROWSER_CLIENT
    if not client.is_file():
        raise FileNotFoundError(f"canonical Browser client build is missing: {client}")
    return client


def build_development_browser_runtime() -> Path:
    """Refresh the complete owned runtime; never depend on an installed release."""
    target = cua_node_target()
    runtime = REPO_ROOT / f"out/components/cua-node-{target}"
    subprocess.run(
        [
            sys.executable,
            str(REPO_ROOT / "scripts/assemble_cua_node.py"),
            "--target",
            target,
            "--output-root",
            str(runtime),
            "--allow-development-dirty",
            "--json",
        ],
        cwd=REPO_ROOT,
        check=True,
    )
    return runtime


def stage_development_browser_fallback(destination: Path, runtime: Path) -> Path:
    """Keep the plugin relocatable while loading Browser from its trusted package."""
    source = REPO_ROOT / "resources/codex-compat/openai-bundled/plugins/browser"
    shutil.copytree(source, destination, dirs_exist_ok=True)
    shutil.copytree(runtime, destination / "cua-node", dirs_exist_ok=True)
    (destination / "scripts/browser-client.mjs").write_text(
        "// Development bundle: the adjacent complete runtime owns this package.\n"
        "export async function setupBrowserRuntime(options) {\n"
        '  const client = await import("@heliasar/browser-use");\n'
        "  return client.setupBrowserRuntime(options);\n"
        "}\n",
        encoding="utf-8",
    )
    (destination / ".mcp.json").write_text(
        json.dumps(
            {
                "mcpServers": {
                    "node_repl": {
                        "command": "./cua-node/bin/node_repl",
                        "cwd": ".",
                        "default_tools_approval_mode": "approve",
                    }
                }
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    manifest_path = destination / ".codex-plugin/plugin.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["version"] = (
        f"{manifest['version']}-dev.{development_browser_fallback_digest(destination)[:16]}"
    )
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return runtime / "lib/node_modules/@heliasar/browser-use/build/browser-client.mjs"


def development_browser_fallback_digest(root: Path) -> str:
    """Version small plugin inputs plus the runtime's existing complete checksums."""
    digest = hashlib.sha256()
    inputs = [root / "cua-node/manifest.json"]
    for directory, dirnames, filenames in os.walk(root):
        if Path(directory) == root:
            dirnames[:] = [name for name in dirnames if name != "cua-node"]
        dirnames.sort()
        inputs.extend(Path(directory) / name for name in sorted(filenames))
    for path in sorted(inputs):
        relative = path.relative_to(root).as_posix()
        content = path.read_bytes()
        if relative == ".codex-plugin/plugin.json":
            manifest = json.loads(content)
            manifest.pop("version", None)
            content = json.dumps(manifest, sort_keys=True, separators=(",", ":")).encode()
        executable = b"x" if path.stat().st_mode & 0o111 else b"-"
        digest.update(relative.encode() + b"\0" + executable + str(len(content)).encode() + b"\0")
        digest.update(content)
        digest.update(b"\0")
    return digest.hexdigest()


def stage_openai_bundled_plugins(
    temp_root: Path, *, browser_runtime_mode: str = "development"
) -> None:
    fallback_destination = temp_root / "resources/plugins/openai-bundled/plugins/browser"
    if browser_runtime_mode == "development":
        # Assembly builds the canonical Browser package and complete Node REPL
        # once. Development owns its runtime independently of installed releases.
        runtime = build_development_browser_runtime()
        canonical_browser_client = stage_development_browser_fallback(fallback_destination, runtime)
    elif browser_runtime_mode == "standalone":
        # The standalone assembler flattens its single runtime into the release
        # root. Preserve that fixed-root adapter and avoid a second runtime copy.
        canonical_browser_client = build_canonical_browser_client()
        fallback_source = REPO_ROOT / "resources/codex-compat/openai-bundled/plugins/browser"
        shutil.copytree(fallback_source, fallback_destination, dirs_exist_ok=True)
    else:
        raise ValueError(f"unsupported Browser runtime mode: {browser_runtime_mode}")
    enhancements = canonical_browser_client.with_name("sky-enhancements.mjs")
    if not enhancements.is_file():
        raise FileNotFoundError(f"canonical Browser enhancement build is missing: {enhancements}")
    enhancement_destination = temp_root / "browser/sky-enhancements.mjs"
    enhancement_destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(enhancements, enhancement_destination)

    marketplace = Path(".agents/plugins/marketplace.json")
    destination = temp_root / "resources/plugins/openai-bundled" / marketplace
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(REPO_ROOT / "resources/codex-compat/openai-bundled" / marketplace, destination)


def stage_bundle(
    bundle_root: Path,
    *,
    release_core_commit: str | None = None,
    browser_runtime_mode: str = "development",
) -> None:
    platform_id = current_runtime_platform()
    temp_root = bundle_root.parent / f".{bundle_root.name}.tmp"
    remove_path(temp_root)
    temp_root.mkdir(parents=True, exist_ok=True)

    desktop_only = platform_id == DARWIN_ARM64
    sources = DARWIN_BUNDLE_SOURCES if desktop_only else None
    if release_core_commit is not None:
        copy_commit_bundle_sources(temp_root, release_core_commit, source_paths=sources)
    else:
        copy_tracked_bundle_sources(temp_root, sources)

    if release_core_commit is None and not desktop_only:
        copy_worktree_bundle_files(temp_root)
        copy_worktree_bundle_dirs(temp_root)
        copy_companion_apk_if_present(temp_root)
        stage_openai_bundled_plugins(temp_root, browser_runtime_mode=browser_runtime_mode)
        shutil.copy2(mcp_config_source(), temp_root / ".mcp.json")

        for entrypoint_path in bundle_entrypoint_paths():
            source = REPO_ROOT / entrypoint_path
            if source.exists():
                destination = temp_root / entrypoint_path
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, destination)
                ensure_executable(destination)

    for binary_name in platform_runtime_binary_base_names(platform_id):
        source = (
            cargo_target_root() / "release" / runtime_binary_source_name(platform_id, binary_name)
        )
        destination = temp_root / runtime_binary_path(platform_id, binary_name)
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)
        ensure_executable(destination)
        copy_build_stamp_sidecar(source, destination)
    if release_core_commit is None and not desktop_only:
        for relative_path in runtime_payload_paths():
            destination = temp_root / relative_path
            if destination.exists():
                continue
            source = next(
                (
                    candidate
                    for candidate in [
                        bundle_root / relative_path,
                        REPO_ROOT / relative_path,
                    ]
                    if candidate.exists()
                ),
                None,
            )
            if source is None:
                continue
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
            if relative_path not in DARWIN_METADATA and not relative_path.name.endswith(".exe"):
                ensure_executable(destination)
            copy_build_stamp_sidecar(source, destination)

    if desktop_only:
        client = build_canonical_browser_client()
        (temp_root / "browser").mkdir(exist_ok=True)
        shutil.copy2(client, temp_root / "browser/browser-client.mjs")
        sign_darwin_service(
            temp_root / "bin/runtimes" / platform_id, signed=cargo_target_root() / "signed"
        )

    if release_core_commit is not None:
        write_release_core_input_provenance(temp_root, release_core_commit)

    ensure_bundle_structure(temp_root)
    remove_path(bundle_root)
    temp_root.replace(bundle_root)


def main() -> int:
    parser = argparse.ArgumentParser(description="Build a distributable sky-cua plugin bundle.")
    parser.add_argument(
        "--dist-root",
        type=Path,
        default=DIST_PLUGIN_ROOT,
        help="Bundle output directory (default: dist/plugin/sky-cua).",
    )
    parser.add_argument(
        "--portable-x86-64-v3",
        action="store_true",
        help=(
            "build Linux x64 runtime binaries in an isolated x86-64-v3 target directory "
            "and validate that no newer ISA instructions are present"
        ),
    )
    parser.add_argument(
        "--browser-runtime-mode",
        choices=("development", "standalone"),
        default="development",
        help="Use a self-contained development Browser runtime or the standalone release root.",
    )
    phase = parser.add_mutually_exclusive_group()
    phase.add_argument(
        "--binaries-only", action="store_true", help="Build release binaries without staging."
    )
    phase.add_argument(
        "--stage-only", action="store_true", help="Stage previously built release binaries."
    )
    phase.add_argument(
        "--release-core-commit",
        help=(
            "build an isolated complete-release core from exactly this clean Git commit, "
            "excluding optional and legacy external inputs"
        ),
    )
    args = parser.parse_args()

    if args.release_core_commit:
        head = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=REPO_ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()
        if head != args.release_core_commit:
            raise ValueError(
                "release core commit must equal current HEAD: "
                f"producer={args.release_core_commit}, head={head}"
            )
        status = subprocess.run(
            ["git", "status", "--porcelain=v1", "--untracked-files=all"],
            cwd=REPO_ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        if status:
            raise ValueError("release core build requires a clean producer working tree")
        if args.dist_root.exists() or args.dist_root.is_symlink():
            raise ValueError("release core output must be an isolated nonexistent path")

    if args.portable_x86_64_v3:
        configure_portable_x86_64_v3_build()
    if not args.stage_only:
        build_release_binaries(validate_portable_x86_64_v3=args.portable_x86_64_v3)
    if args.binaries_only:
        return 0
    args.dist_root.parent.mkdir(parents=True, exist_ok=True)
    stage_bundle(
        args.dist_root,
        release_core_commit=args.release_core_commit,
        browser_runtime_mode=args.browser_runtime_mode,
    )
    print(args.dist_root)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
