from __future__ import annotations

import errno
import hashlib
import json
import os
import platform
import plistlib
import re
import shutil
import signal
import stat
import struct
import subprocess
import sys
import time
import tomllib
from collections.abc import Mapping
from contextlib import suppress
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

PLUGIN_NAME = "sky-cua"
PLUGIN_CHANNEL = "local"
PLUGIN_ID = f"{PLUGIN_NAME}@{PLUGIN_CHANNEL}"
# Codex Desktop detects Computer Use plugins by the built-in plugin name
# "computer-use", so this compat id is the single enabled computer-use plugin
# for the codex host. The sky-cua channel id stays installed but disabled; the
# active payload is selected by retargeting the compat plugin root's .mcp.json
# at the local cache payload (see docs/operations/plugin-release.md).
COMPUTER_USE_COMPAT_PLUGIN_ID = "computer-use@openai-bundled"
BROWSER_COMPAT_PLUGIN_IDS = ("browser@openai-bundled",)
RETIRED_BROWSER_PLUGIN_ID = "browser-use@openai-bundled"
SKY_CUA_SKILLS = ("computer-use", "browser-use", "phone-use")
SHARED_AGENT_SKILL_OVERRIDES_BEGIN = "# BEGIN sky-cua managed shared-agent skill overrides"
SHARED_AGENT_SKILL_OVERRIDES_NOTE = (
    "# Shared copies stay available to non-Codex agents; plugin skills are canonical in Codex."
)
SHARED_AGENT_SKILL_OVERRIDES_END = "# END sky-cua managed shared-agent skill overrides"
REPO_ROOT = Path(__file__).resolve().parents[1]
DIST_PLUGIN_ROOT = REPO_ROOT / "dist" / "plugin" / PLUGIN_NAME
DEFAULT_CODEX_HOME = Path.home() / ".codex"
INSTALLED_PLUGIN_ROOT = (
    DEFAULT_CODEX_HOME / "plugins" / "cache" / PLUGIN_CHANNEL / PLUGIN_NAME / "local"
)
LINUX_X64 = "linux-x64"
LINUX_ARM64 = "linux-arm64"
WINDOWS_X64 = "windows-x64"
DARWIN_ARM64 = "darwin-arm64"
DARWIN_APP = Path("Sky CUA Service.app")
DARWIN_SERVICE = DARWIN_APP / "Contents/MacOS/sky-cua-service"
DARWIN_APP_METADATA = (
    DARWIN_APP / "Contents/Info.plist",
    DARWIN_APP / "Contents/_CodeSignature/CodeResources",
)
DARWIN_ID = "com.heliasar.sky-cua.service"
DARWIN_LOCAL_ID = f"{DARWIN_ID}.local"
DARWIN_DEV_ID_OID = "1.2.840.113635.100.6.1.13"
DARWIN_DEV_ID_CA_OID = "1.2.840.113635.100.6.2.6"
DARWIN_APPLE_DEV_OID = "1.2.840.113635.100.6.1.12"
DARWIN_WWDR_CA_OID = "1.2.840.113635.100.6.2.1"
DARWIN_SIGNING_IDENTITY_ENV = "SKY_CUA_MACOS_SIGNING_IDENTITY"
DARWIN_SIGNING_KEYCHAIN_ENV = "SKY_CUA_MACOS_SIGNING_KEYCHAIN"
DARWIN_SIGNING_TEAM_ENV = "SKY_CUA_MACOS_SIGNING_TEAM"
DARWIN_ALLOW_IDENTITY_CHANGE_ENV = "SKY_CUA_ALLOW_SIGNING_IDENTITY_CHANGE"
DARWIN_IDENTITY_LINE_RE = re.compile(
    r'^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"((Developer ID Application|Apple Development): [^"]+)"\s*$'
)
DARWIN_TEAM_ID_RE = re.compile(r"^[A-Z0-9]{10}$")
DARWIN_METADATA = tuple(Path("bin/runtimes") / DARWIN_ARM64 / path for path in DARWIN_APP_METADATA)
REQUIRED_RUNTIME_PLATFORMS = (LINUX_X64, LINUX_ARM64, WINDOWS_X64)
SUPPORTED_RUNTIME_PLATFORMS = (*REQUIRED_RUNTIME_PLATFORMS, DARWIN_ARM64)
RUNTIME_BINARY_BASE_NAMES = ("sky-cua-client", "sky-cua-service", "sky-cua-overlay-host")
BUILD_STAMP_SUFFIX = ".buildstamp.json"
LINUX_RUNTIME_BINARY_BASE_NAMES = (
    *RUNTIME_BINARY_BASE_NAMES,
    "sky-cua-cosmic-helper",
    "sky-cua-input-helper",
)
UNIX_RUNTIME_ENTRYPOINT_PATHS = tuple(Path("bin") / name for name in RUNTIME_BINARY_BASE_NAMES)
UNIX_PRE_FLIGHT_ENTRYPOINT_PATHS = (Path("bin") / "sky-cua-browser-preflight",)
TAG_VERSION_RE = re.compile(r"^v(?P<version>\d+\.\d+\.\d+)$")
SIGTERM = signal.SIGTERM
SIGKILL = getattr(signal, "SIGKILL", SIGTERM)


def executable_name(name: str) -> str:
    if sys.platform == "win32":
        return f"{name}.exe"
    return name


def current_runtime_platform() -> str:
    machine = platform.machine().lower()
    if machine in {"x86_64", "amd64"}:
        if sys.platform == "win32":
            return WINDOWS_X64
        if sys.platform == "linux":
            return LINUX_X64
    if machine in {"aarch64", "arm64"}:
        if sys.platform == "darwin":
            return DARWIN_ARM64
        if sys.platform == "linux":
            return LINUX_ARM64
    raise RuntimeError(f"unsupported sky-cua runtime platform: {sys.platform}/{machine}")


def cua_node_target() -> str:
    platform_id = current_runtime_platform()
    if platform_id == LINUX_X64:
        return "linux-x64-glibc"
    if platform_id == DARWIN_ARM64:
        return DARWIN_ARM64
    raise RuntimeError(f"unsupported sky-cua standalone target: {platform_id}")


def _codesign(*args: str | Path) -> None:
    subprocess.run(["/usr/bin/codesign", *args], check=True)


def _codesign_capture(*args: str | Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["/usr/bin/codesign", *args], check=True, capture_output=True, text=True)


def _find_darwin_signing_identities(keychain: str | None = None) -> str:
    command = ["/usr/bin/security", "find-identity", "-v", "-p", "codesigning"]
    if keychain is not None:
        command.append(keychain)
    result = subprocess.run(command, check=True, capture_output=True, text=True)
    return result.stdout


def choose_darwin_signing_identity(identities_output: str) -> tuple[str, str]:
    """Select an unambiguous persistent Apple-anchored signing identity, or ad-hoc '-'.

    Prefers Developer ID Application over Apple Development. Fails closed when a
    tier has multiple distinct certificates so builds never guess which team or
    identity to pin into macOS TCC grants.
    """
    tiers: dict[str, dict[str, str]] = {
        "Developer ID Application": {},
        "Apple Development": {},
    }
    for line in identities_output.splitlines():
        match = DARWIN_IDENTITY_LINE_RE.match(line)
        if not match:
            continue
        fingerprint, label, kind = match.group(1).upper(), match.group(2), match.group(3)
        tiers[kind].setdefault(fingerprint, label)

    for kind in ("Developer ID Application", "Apple Development"):
        found = tiers[kind]
        if len(found) == 1:
            fingerprint, label = next(iter(found.items()))
            return fingerprint, label
        if len(found) > 1:
            raise ValueError(
                f"multiple {kind} signing identities are available; set "
                f"{DARWIN_SIGNING_IDENTITY_ENV} to the 40-character SHA-1 fingerprint "
                "(or '-' for ad-hoc)"
            )
    return "-", "ad-hoc"


def resolve_darwin_signing_identity(
    env: Mapping[str, str] | None = None,
) -> tuple[str, str | None]:
    """Resolve the (identity, keychain) pair used to sign Sky CUA Service.app."""
    active_env = os.environ if env is None else env
    keychain = active_env.get(DARWIN_SIGNING_KEYCHAIN_ENV)
    if keychain is not None:
        keychain = keychain.strip()
        if not keychain:
            raise ValueError(f"{DARWIN_SIGNING_KEYCHAIN_ENV} must not be empty when set")

    if DARWIN_SIGNING_IDENTITY_ENV in active_env:
        identity = active_env[DARWIN_SIGNING_IDENTITY_ENV]
        if identity == "-":
            return "-", None
        if not re.fullmatch(r"[a-fA-F0-9]{40}", identity):
            raise ValueError(
                f"{DARWIN_SIGNING_IDENTITY_ENV} must be '-' or a 40-character certificate SHA-1 fingerprint"
            )
        return identity.upper(), keychain

    if sys.platform != "darwin":
        return "-", None

    identity, _label = choose_darwin_signing_identity(_find_darwin_signing_identities(keychain))
    if identity == "-" and keychain is not None:
        raise ValueError(
            f"no valid Developer ID Application or Apple Development signing identity found in "
            f"{DARWIN_SIGNING_KEYCHAIN_ENV}={keychain!r}"
        )
    return identity, (keychain if identity != "-" else None)


def darwin_service_requirement(
    identifier: str,
    *,
    team_id: str | None = None,
    env: Mapping[str, str] | None = None,
) -> str:
    """Return the codesign verification requirement for Sky CUA Service.app."""
    active_env = os.environ if env is None else env
    resolved_team = active_env.get(DARWIN_SIGNING_TEAM_ENV) if team_id is None else team_id
    if resolved_team is not None and not DARWIN_TEAM_ID_RE.fullmatch(resolved_team):
        raise ValueError(
            f"{DARWIN_SIGNING_TEAM_ENV} must be a 10-character Apple Team ID (e.g. AB12CD34EF)"
        )
    if identifier == DARWIN_LOCAL_ID:
        if resolved_team is not None:
            raise ValueError(
                f"refusing ad-hoc local bundle ({DARWIN_LOCAL_ID}) when "
                f"{DARWIN_SIGNING_TEAM_ENV} is pinned"
            )
        return f'identifier "{identifier}"'
    if identifier != DARWIN_ID:
        raise ValueError("unexpected sky-cua service app identity")

    requirement = (
        f'identifier "{identifier}" and anchor apple generic and ('
        f"(certificate 1[field.{DARWIN_DEV_ID_CA_OID}] exists and "
        f"certificate leaf[field.{DARWIN_DEV_ID_OID}] exists) or "
        f"(certificate 1[field.{DARWIN_WWDR_CA_OID}] exists and "
        f"certificate leaf[field.{DARWIN_APPLE_DEV_OID}] exists)"
        ") and certificate leaf[subject.OU] exists"
    )
    if resolved_team is not None:
        requirement += f' and certificate leaf[subject.OU] = "{resolved_team}"'
    return requirement


def darwin_designated_requirement(app: Path) -> str:
    """Read the embedded designated requirement string from a signed app bundle."""
    result = _codesign_capture("-dr-", app)
    for stream in (result.stdout, result.stderr):
        for line in stream.splitlines():
            stripped = line.strip()
            if stripped.startswith("designated => "):
                requirement = stripped.removeprefix("designated => ").strip()
                if requirement:
                    return requirement
    raise ValueError(f"missing designated requirement on {app}")


def darwin_signing_details(app: Path) -> dict[str, Any]:
    """Read bundle ID, designated requirement, team ID, CDHash, and authority chain."""
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    details: dict[str, Any] = {
        "bundle_id": info.get("CFBundleIdentifier"),
        "designated_requirement": None,
        "team_id": None,
        "cdhash": None,
        "authorities": [],
        "signing_class": "ad-hoc" if info.get("CFBundleIdentifier") == DARWIN_LOCAL_ID else "other",
    }
    if sys.platform != "darwin":
        return details

    details["designated_requirement"] = darwin_designated_requirement(app)
    result = _codesign_capture("-dv", "--verbose=4", app)
    authorities: list[str] = []
    for line in f"{result.stdout}\n{result.stderr}".splitlines():
        if line.startswith("Authority="):
            authorities.append(line.removeprefix("Authority="))
        elif line.startswith("TeamIdentifier="):
            team = line.removeprefix("TeamIdentifier=").strip()
            details["team_id"] = None if team in ("", "not set") else team
        elif line.startswith("CDHash="):
            details["cdhash"] = line.removeprefix("CDHash=").strip()
    details["authorities"] = authorities
    if authorities and authorities[0].startswith("Developer ID Application:"):
        details["signing_class"] = "developer-id"
    elif authorities and authorities[0].startswith("Apple Development:"):
        details["signing_class"] = "apple-development"
    elif not authorities:
        details["signing_class"] = "ad-hoc"
    return details


def sign_darwin_service(
    directory: Path, *, env: Mapping[str, str] | None = None, signed: Path | None = None
) -> None:
    """Sign the staged native app once. Installers must preserve that signature.

    A certificate signature contains the time it was made, so signing the same app again
    gives different bytes. `signed` is a folder that keeps every signed app. A later build
    of the same app gets the signature that was tested.
    """

    def digest(tree: Path) -> str:
        found = hashlib.sha256()
        for path in sorted(tree.rglob("*")):
            if path.is_symlink() or not (path.is_dir() or path.is_file()):
                raise ValueError(f"unexpected file type in the service app: {path}")
            content = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else ""
            mode = oct(path.stat().st_mode & 0o777)
            found.update(json.dumps([str(path.relative_to(tree)), mode, content]).encode())
        return found.hexdigest()

    identity, keychain = resolve_darwin_signing_identity(env)
    identifier = DARWIN_LOCAL_ID if identity == "-" else DARWIN_ID
    info = {
        "CFBundleIdentifier": identifier,
        "CFBundleExecutable": DARWIN_SERVICE.name,
        "CFBundleName": DARWIN_APP.stem,
        "CFBundlePackageType": "APPL",
        "CFBundleVersion": "1",
        "LSUIElement": True,
    }
    (directory / DARWIN_APP_METADATA[0]).write_bytes(plistlib.dumps(info))
    app = directory / DARWIN_APP
    timestamp = "--timestamp=none" if identity == "-" else "--timestamp"
    options = ["--force", "--sign", identity, "--options", "runtime", timestamp]
    kept = None
    if signed is not None and identity != "-":
        unsigned = hashlib.sha256(json.dumps([options, digest(app)]).encode()).hexdigest()
        kept = signed / unsigned
        # An entry holds one app, whose folder is named after its content.
        for earlier in kept.glob("*"):
            if digest(earlier) != earlier.name:
                raise ValueError(f"the kept service app changed. Delete it: {earlier}")
            os.utime(kept)  # Its age decides when it may be deleted.
            remove_path(app)
            shutil.copytree(earlier, app)
            verify_darwin_service(directory, env=env)
            return

    if keychain is not None:
        options += ["--keychain", str(keychain)]
    _codesign(*options, app)
    verify_darwin_service(directory, env=env)

    if kept is not None:
        partial = kept.with_suffix(".partial")
        remove_path(partial)
        shutil.copytree(app, partial / digest(app))
        remove_path(kept)
        partial.rename(kept)


def verify_darwin_service(directory: Path, *, env: Mapping[str, str] | None = None) -> None:
    info = plistlib.loads((directory / DARWIN_APP_METADATA[0]).read_bytes())
    identifier = info.get("CFBundleIdentifier")
    if (
        identifier not in (DARWIN_ID, DARWIN_LOCAL_ID)
        or info.get("CFBundleExecutable") != DARWIN_SERVICE.name
        or info.get("CFBundleName") != DARWIN_APP.stem
    ):
        raise ValueError("unexpected sky-cua service app identity")
    if sys.platform == "darwin":
        requirement = darwin_service_requirement(identifier, env=env)
        app = directory / DARWIN_APP
        _codesign("--verify", "--strict", "-R=" + requirement, app)
        if identifier == DARWIN_ID:
            designated = darwin_designated_requirement(app)
            if "cdhash" in designated.lower():
                raise ValueError(
                    "signed sky-cua service app must not use a cdhash designated requirement"
                )


def verify_darwin_upgrade_compatibility(
    existing_runtime: Path,
    incoming_runtime: Path,
    *,
    env: Mapping[str, str] | None = None,
) -> None:
    """Prevent an in-place upgrade from silently changing a signed service's TCC identity.

    Upgrading ad-hoc `.local` to ad-hoc `.local` or migrating ad-hoc `.local` to a
    persistent signed `DARWIN_ID` app is always allowed. Replacing an existing
    persistent signed `DARWIN_ID` app requires an identical designated requirement
    (and passing `-R=<existing_dr>`) unless SKY_CUA_ALLOW_SIGNING_IDENTITY_CHANGE=1.
    """
    active_env = os.environ if env is None else env
    if active_env.get(DARWIN_ALLOW_IDENTITY_CHANGE_ENV) == "1":
        return

    existing_plist = existing_runtime / DARWIN_APP_METADATA[0]
    if not existing_plist.is_file():
        return
    existing_id = plistlib.loads(existing_plist.read_bytes()).get("CFBundleIdentifier")
    if existing_id != DARWIN_ID:
        return

    incoming_id = plistlib.loads((incoming_runtime / DARWIN_APP_METADATA[0]).read_bytes()).get(
        "CFBundleIdentifier"
    )
    if incoming_id != DARWIN_ID:
        raise ValueError(
            "refusing to replace signed sky-cua service "
            f"({DARWIN_ID}) with {incoming_id!r}; set "
            f"{DARWIN_ALLOW_IDENTITY_CHANGE_ENV}=1 to allow changing signing identity"
        )

    if sys.platform != "darwin":
        return

    existing_app = existing_runtime / DARWIN_APP
    incoming_app = incoming_runtime / DARWIN_APP
    try:
        existing_dr = darwin_designated_requirement(existing_app)
        incoming_dr = darwin_designated_requirement(incoming_app)
    except (subprocess.CalledProcessError, ValueError) as exc:
        raise ValueError(
            "refusing to replace signed sky-cua service without matching designated requirements; "
            f"set {DARWIN_ALLOW_IDENTITY_CHANGE_ENV}=1 to override"
        ) from exc

    if "cdhash" in existing_dr.lower() or existing_dr != incoming_dr:
        raise ValueError(
            "refusing to replace sky-cua service with a different signing identity; "
            f"set {DARWIN_ALLOW_IDENTITY_CHANGE_ENV}=1 to override"
        )
    try:
        _codesign("--verify", "--strict", "-R=" + existing_dr, incoming_app)
    except subprocess.CalledProcessError as exc:
        raise ValueError(
            "incoming sky-cua service does not satisfy the installed service's signing requirement; "
            f"set {DARWIN_ALLOW_IDENTITY_CHANGE_ENV}=1 to override"
        ) from exc


def validate_darwin_runtime(directory: Path, *, raw: bool = False) -> None:
    """Check thin arm64 Mach-O executables and the packaged service before replacement."""
    for name in RUNTIME_BINARY_BASE_NAMES:
        path = directory / (DARWIN_SERVICE if not raw and name == DARWIN_SERVICE.name else name)
        if path.is_symlink() or not path.is_file():
            raise FileNotFoundError(f"bundle binary not found: {path}")
        with path.open("rb") as binary:
            header = binary.read(32)
        # mach_header_64: magic, CPU type, CPU subtype, file type.
        if len(header) != 32 or struct.unpack_from("<II4xI", header) != (0xFEEDFACF, 0x0100000C, 2):
            raise ValueError(f"expected a darwin-arm64 Mach-O executable: {path}")

    if raw:
        return
    for relative in (*DARWIN_APP_METADATA, DARWIN_SERVICE):
        if any((directory / part).is_symlink() for part in (relative, *relative.parents)):
            raise ValueError(f"unexpected symlink in sky-cua service app: {relative}")
        if not (directory / relative).is_file():
            raise FileNotFoundError(f"missing sky-cua service app file: {relative}")
    verify_darwin_service(directory)


def mark_darwin_service_installed(directory: Path) -> None:
    # copy2 preserves build time, which can predate the running daemon. The
    # macOS client compares this mtime with the socket peer's start time.
    os.utime(directory / DARWIN_SERVICE)


def runtime_binary_path(platform_id: str, binary_name: str) -> Path:
    if binary_name not in platform_runtime_binary_base_names(platform_id):
        raise ValueError(f"unknown runtime binary: {binary_name}")
    if platform_id == WINDOWS_X64:
        return Path("bin") / f"{binary_name}.exe"
    if platform_id == DARWIN_ARM64 and binary_name == DARWIN_SERVICE.name:
        return Path("bin/runtimes") / platform_id / DARWIN_SERVICE
    return Path("bin") / "runtimes" / platform_id / binary_name


def runtime_binary_source_name(platform_id: str, binary_name: str) -> str:
    runtime_binary_path(platform_id, binary_name)
    return f"{binary_name}.exe" if platform_id == WINDOWS_X64 else binary_name


def platform_runtime_binary_base_names(platform_id: str) -> tuple[str, ...]:
    if platform_id in {LINUX_X64, LINUX_ARM64}:
        return LINUX_RUNTIME_BINARY_BASE_NAMES
    if platform_id in {WINDOWS_X64, DARWIN_ARM64}:
        return RUNTIME_BINARY_BASE_NAMES
    raise ValueError(f"unknown runtime platform: {platform_id}")


def platform_runtime_binary_paths(platform_id: str) -> list[Path]:
    return [
        runtime_binary_path(platform_id, name)
        for name in platform_runtime_binary_base_names(platform_id)
    ]


def all_runtime_binary_paths() -> list[Path]:
    return [
        path
        for platform_id in SUPPORTED_RUNTIME_PLATFORMS
        for path in platform_runtime_binary_paths(platform_id)
    ]


def runtime_payload_paths() -> list[Path]:
    return [*all_runtime_binary_paths(), *DARWIN_METADATA]


def all_runtime_binary_names() -> list[str]:
    return [path.as_posix().removeprefix("bin/") for path in all_runtime_binary_paths()]


def runtime_binary_names() -> list[str]:
    return [path.name for path in platform_runtime_binary_paths(current_runtime_platform())]


def runtime_entrypoint_paths() -> list[Path]:
    return [Path("bin") / executable_name(name) for name in RUNTIME_BINARY_BASE_NAMES]


def bundle_entrypoint_paths() -> list[Path]:
    if sys.platform == "darwin":
        return list(UNIX_RUNTIME_ENTRYPOINT_PATHS)
    return sorted(
        {
            *UNIX_RUNTIME_ENTRYPOINT_PATHS,
            *UNIX_PRE_FLIGHT_ENTRYPOINT_PATHS,
            *runtime_entrypoint_paths(),
        },
        key=lambda path: path.as_posix(),
    )


def version_from_tag(tag: str) -> str:
    match = TAG_VERSION_RE.match(tag)
    if match is None:
        raise ValueError(f"release tag must look like vX.Y.Z, got {tag!r}")
    return match.group("version")


def update_plugin_manifest_version(bundle_root: Path, version: str) -> None:
    for manifest_path in (
        bundle_root / ".codex-plugin" / "plugin.json",
        bundle_root / ".claude-plugin" / "plugin.json",
    ):
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest["version"] = version
        manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def merge_runtime_artifacts(bundle_root: Path, artifacts_root: Path) -> None:
    """Merge per-platform runtime artifacts into one multi-platform bundle.

    Copies each platform's staged binaries (`<artifacts_root>/<platform>/`,
    produced by `package_runtime_artifact.py` on that platform's native host)
    into the bundle's `bin/runtimes/<platform>/` layout, requiring the full
    `REQUIRED_RUNTIME_PLATFORMS` set so a fat bundle is never shipped with a
    platform silently missing. This is the cross-build assembly step with no
    marketplace dependency; the standalone Linux build does not use it, but a
    future multi-platform/Windows package would.
    """
    missing: list[str] = []
    for platform_id in SUPPORTED_RUNTIME_PLATFORMS:
        platform_root = artifacts_root / platform_id
        if platform_id == DARWIN_ARM64:
            if not platform_root.exists():
                continue
            validate_darwin_runtime(platform_root)
            for relative in DARWIN_APP_METADATA:
                metadata = bundle_root / "bin/runtimes" / platform_id / relative
                metadata.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(platform_root / relative, metadata)
        for binary_name in platform_runtime_binary_base_names(platform_id):
            source = platform_root / runtime_binary_source_name(platform_id, binary_name)
            if platform_id == DARWIN_ARM64 and binary_name == DARWIN_SERVICE.name:
                source = platform_root / DARWIN_SERVICE
            destination = bundle_root / runtime_binary_path(platform_id, binary_name)
            if not source.exists():
                missing.append(str(source))
                continue
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
            source_stamp = source.with_name(source.name + BUILD_STAMP_SUFFIX)
            destination_stamp = destination.with_name(destination.name + BUILD_STAMP_SUFFIX)
            if source_stamp.exists():
                shutil.copy2(source_stamp, destination_stamp)
            else:
                remove_path(destination_stamp)
            if not destination.name.endswith(".exe"):
                ensure_executable(destination)
    if missing:
        raise FileNotFoundError(f"runtime artifact set is missing required binaries: {missing}")


def build_bundle() -> None:
    subprocess.run([sys.executable, str(REPO_ROOT / "scripts" / "build_plugin.py")], check=True)


def mcp_config_source() -> Path:
    return REPO_ROOT / ".mcp.json"


def ensure_executable(path: Path) -> None:
    if sys.platform == "win32":
        return
    try:
        mode = path.stat().st_mode
        path.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    except FileNotFoundError:
        pass
    except PermissionError as exc:
        print(f"warning: cannot make {path} executable: {exc}", file=sys.stderr)


def remove_path(path: Path) -> None:
    if not path.exists() and not path.is_symlink():
        return
    if path.is_symlink() or path.is_file():
        path.unlink()
        return
    for attempt in range(3):
        try:
            shutil.rmtree(path)
            return
        except OSError as exc:
            if exc.errno != errno.ENOTEMPTY or attempt == 2:
                raise
            time.sleep(0.05)


def copytree_replace(src: Path, dst: Path) -> None:
    remove_path(dst)
    shutil.copytree(src, dst)


def copytree_replace_preserving_platform_binaries(src: Path, dst: Path) -> None:
    preserved_root = dst.parent / f".{dst.name}.preserved-bin"
    remove_path(preserved_root)
    preserved: list[tuple[Path, Path, Path | None]] = []
    for relative_binary_path in runtime_payload_paths():
        source_binary = src / relative_binary_path
        destination_binary = dst / relative_binary_path
        if source_binary.exists() or not destination_binary.exists():
            continue
        preserved_binary = preserved_root / relative_binary_path
        preserved_binary.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(destination_binary, preserved_binary)
        destination_stamp = destination_binary.with_name(
            destination_binary.name + BUILD_STAMP_SUFFIX
        )
        preserved_stamp = preserved_binary.with_name(preserved_binary.name + BUILD_STAMP_SUFFIX)
        if destination_stamp.exists():
            shutil.copy2(destination_stamp, preserved_stamp)
        else:
            preserved_stamp = None
        preserved.append((relative_binary_path, preserved_binary, preserved_stamp))

    try:
        copytree_replace(src, dst)
        for relative_binary_path, preserved_binary, preserved_stamp in preserved:
            restored_binary = dst / relative_binary_path
            if restored_binary.exists():
                continue
            restored_binary.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(preserved_binary, restored_binary)
            restored_stamp = restored_binary.with_name(restored_binary.name + BUILD_STAMP_SUFFIX)
            if preserved_stamp is not None:
                shutil.copy2(preserved_stamp, restored_stamp)
            else:
                remove_path(restored_stamp)
            if (
                relative_binary_path not in DARWIN_METADATA
                and not relative_binary_path.name.endswith(".exe")
            ):
                ensure_executable(restored_binary)
    finally:
        remove_path(preserved_root)


def stop_windows_cache_processes(cache_root: Path) -> None:
    if sys.platform != "win32":
        return
    resolved_cache_root = str(cache_root.resolve())
    escaped_cache_root = resolved_cache_root.replace("'", "''")
    script = (
        "$cacheRoot = '" + escaped_cache_root + "'; "
        "$cacheRoot = [System.IO.Path]::GetFullPath($cacheRoot).TrimEnd('\\'); "
        "$cachePrefix = ($cacheRoot + '\\').ToLowerInvariant(); "
        "$matches = Get-CimInstance Win32_Process | Where-Object { "
        "$path = $_.ExecutablePath; "
        "if ($path) { "
        "$full = [System.IO.Path]::GetFullPath($path).ToLowerInvariant(); "
        "$full.StartsWith($cachePrefix) "
        "} elseif ($_.CommandLine) { "
        "$commandLine = $_.CommandLine.TrimStart('\"').ToLowerInvariant(); "
        "$commandLine.StartsWith($cachePrefix) "
        "} else { $false } "
        "}; "
        "$matches | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }"
    )
    subprocess.run(["powershell", "-NoProfile", "-Command", script], check=True)


def stop_unix_runtime_processes(
    search_roots: list[Path],
    proc_root: Path = Path("/proc"),
    *,
    match_all_paths: bool = False,
) -> None:
    """Terminate sky-cua runtime processes so hosts respawn fresh binaries.

    By default only processes running from one of `search_roots` are stopped.
    With `match_all_paths`, every sky-cua stack process owned by the current
    user is stopped regardless of path — this reaps zombie processes left by
    an earlier dev build or a stale install (e.g. an overlay host still bound
    to the cursor socket from `target/release/`), which a path-scoped match
    silently misses and which then fight the freshly deployed stack.
    """
    if sys.platform == "win32":
        return
    matches = find_unix_runtime_processes(
        search_roots,
        proc_root=proc_root,
        match_all_paths=match_all_paths,
    )
    for pid, _exe in matches:
        _terminate_process(pid)


def find_unix_runtime_processes(
    search_roots: list[Path],
    proc_root: Path = Path("/proc"),
    *,
    match_all_paths: bool = False,
) -> list[tuple[int, str | None]]:
    """Return current-user sky-cua runtime PIDs and normalized executable paths."""
    if sys.platform == "win32":
        return []
    root_prefixes = [
        _normalize_process_path(root.resolve()) + "/" for root in search_roots if root.exists()
    ]
    if not proc_root.exists() or (not root_prefixes and not match_all_paths):
        return []

    current_pid = os.getpid()
    current_uid = os.getuid()
    matches: list[tuple[int, str | None]] = []
    for entry in proc_root.iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        if pid == current_pid:
            continue
        exe = _read_process_link(entry / "exe")
        cwd = _read_process_link(entry / "cwd")
        cmdline = _read_process_cmdline(entry / "cmdline")
        if match_all_paths:
            # Name-only match, but only for processes this user owns so a
            # deploy never signals another user's sky-cua stack.
            if _process_uid(entry) == current_uid and _is_sky_cua_runtime_binary(exe, cmdline):
                matches.append((pid, exe))
        elif _is_sky_cua_runtime_process(exe, cwd, cmdline, root_prefixes):
            matches.append((pid, exe))
    return matches


def _process_uid(entry: Path) -> int | None:
    try:
        return entry.stat().st_uid
    except OSError:
        return None


SKY_CUA_RUNTIME_BINARIES = frozenset(
    {
        "sky-cua-client",
        "sky-cua-overlay-host",
        "sky-cua-service",
        "sky-cua-cosmic-helper",
        "sky-cua-input-helper",
    }
)


def _is_sky_cua_runtime_binary(exe: str | None, cmdline: str) -> bool:
    if Path(exe or "").name in SKY_CUA_RUNTIME_BINARIES:
        return True
    # A process re-exec'd through a wrapper (bin/../target/release/...) may
    # report the wrapper as exe; fall back to the argv0 binary name.
    argv0 = cmdline.split(" ", 1)[0] if cmdline else ""
    if Path(argv0).name in SKY_CUA_RUNTIME_BINARIES:
        return True
    return _is_sky_cua_node_repl(exe, cmdline)


def _is_sky_cua_node_repl(exe: str | None, cmdline: str) -> bool:
    """Recognize only the bundled Node entrypoint for the persistent CUA REPL."""
    if Path(exe or "").name != "node":
        return False
    arguments = cmdline.split()
    if len(arguments) < 2:
        return False
    cli = Path(_normalize_process_path(Path(arguments[1])))
    if cli.parts[-3:] != ("lib", "node_repl", "cli.js"):
        return False
    node = Path(_normalize_process_path(Path(exe or "")))
    if node.parent.name != "bin":
        return False
    runtime_root = node.parent.parent
    if cli.parents[2] != runtime_root:
        return False
    release_root = runtime_root.parent.parent
    immutable_release_layout = (
        runtime_root.parent.name == "components"
        and runtime_root.name.startswith("cua-node-")
        and re.fullmatch(r"[0-9a-f]{64}", release_root.name) is not None
    )
    generation_layout = release_root.parent.name == "releases"
    packaged_complete_release_layout = (
        release_root.parent.name == "sky-cua" and release_root.parent.parent.name == "resources"
    )
    return immutable_release_layout and (generation_layout or packaged_complete_release_layout)


def _normalize_process_path(path: Path) -> str:
    rendered = str(path)
    if rendered.endswith(" (deleted)"):
        rendered = rendered[: -len(" (deleted)")]
    return os.path.abspath(rendered)


def _read_process_link(path: Path) -> str | None:
    try:
        return _normalize_process_path(path.readlink())
    except OSError:
        return None


def _read_process_cmdline(path: Path) -> str:
    try:
        return path.read_bytes().replace(b"\0", b" ").decode("utf-8", errors="replace")
    except OSError:
        return ""


def _is_sky_cua_runtime_process(
    exe: str | None,
    cwd: str | None,
    cmdline: str,
    root_prefixes: list[str],
) -> bool:
    if not _is_sky_cua_runtime_binary(exe, cmdline):
        return False
    candidates = [candidate for candidate in [exe, cwd, cmdline] if candidate]
    return any(prefix in candidate for prefix in root_prefixes for candidate in candidates)


def _terminate_process(pid: int) -> None:
    try:
        os.kill(pid, SIGTERM)
    except ProcessLookupError:
        return
    deadline = datetime.now(tz=UTC).timestamp() + 3
    while datetime.now(tz=UTC).timestamp() < deadline:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        time.sleep(0.05)
    with suppress(ProcessLookupError):
        os.kill(pid, SIGKILL)


def ensure_bundle_structure(root: Path) -> None:
    platform_id = current_runtime_platform()
    if platform_id == DARWIN_ARM64:
        validate_darwin_runtime(root / "bin/runtimes" / platform_id)
    skills = ("computer-use",) if platform_id == DARWIN_ARM64 else SKY_CUA_SKILLS
    required = [
        root / ".claude-plugin" / "plugin.json",
        root / ".claude-plugin" / "marketplace.json",
        root / ".codex-plugin" / "plugin.json",
        root / ".mcp.json",
        *(root / "skills" / skill_name / "SKILL.md" for skill_name in skills),
        root / "resources" / "app-instructions" / "index.json",
    ]
    if platform_id != DARWIN_ARM64:
        required.append(root / "docs/operations/testing-vm-desktop-smokes.md")
    required.extend(root / path for path in bundle_entrypoint_paths())
    required.extend(root / path for path in platform_runtime_binary_paths(platform_id))
    missing = [str(path) for path in required if not path.exists()]
    if missing:
        raise FileNotFoundError(f"plugin bundle is missing required paths: {missing}")
    for relative_path in [*bundle_entrypoint_paths(), *all_runtime_binary_paths()]:
        binary_path = root / relative_path
        if binary_path.exists() and not relative_path.name.endswith(".exe"):
            ensure_executable(binary_path)


def installed_plugin_root(codex_home: Path) -> Path:
    return codex_home / "plugins" / "cache" / PLUGIN_CHANNEL / PLUGIN_NAME / "local"


def ensure_plugins_feature_enabled(config_text: str) -> str:
    return upsert_toml_key(config_text, "features", "plugins", "true")


def ensure_apps_feature_disabled(config_text: str) -> str:
    return upsert_toml_key(config_text, "features", "apps", "false")


def ensure_fast_mode_enabled(config_text: str) -> str:
    return upsert_toml_key(config_text, "features", "fast_mode", "true")


def ensure_fast_service_tier(config_text: str) -> str:
    config_text = remove_profile_service_tier_overrides(config_text)
    return upsert_top_level_toml_key(config_text, "service_tier", '"fast"')


def set_plugin_enabled(config_text: str, plugin_id: str, *, enabled: bool) -> str:
    rendered = "true" if enabled else "false"
    return upsert_toml_key(config_text, f'plugins."{plugin_id}"', "enabled", rendered)


def upsert_top_level_toml_key(config_text: str, key: str, rendered_value: str) -> str:
    key_re = re.compile(rf"(?m)^\s*{re.escape(key)}\s*=.*$")
    first_section = re.search(r"(?m)^\[", config_text)
    section_start = first_section.start() if first_section else len(config_text)
    top_level = config_text[:section_start]
    rest = config_text[section_start:]

    if key_re.search(top_level):
        return key_re.sub(lambda _: f"{key} = {rendered_value}", top_level, count=1) + rest
    if top_level and not top_level.endswith("\n"):
        top_level += "\n"
    return f"{key} = {rendered_value}\n" + top_level + rest


def remove_profile_service_tier_overrides(config_text: str) -> str:
    lines = config_text.splitlines(keepends=True)
    output: list[str] = []
    in_profile_section = False
    service_tier_re = re.compile(r"^\s*service_tier\s*=.*$")

    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            header = stripped.strip("[]").strip()
            in_profile_section = header.startswith("profiles.")
        if in_profile_section and service_tier_re.match(line):
            continue
        output.append(line)
    return "".join(output)


def upsert_toml_key(config_text: str, header: str, key: str, rendered_value: str) -> str:
    header_line = f"[{header}]"
    section_re = re.compile(rf"(?ms)^\[{re.escape(header)}\]\r?\n(?P<body>.*?)(?=^\[|\Z)")
    key_re = re.compile(rf"(?m)^\s*{re.escape(key)}\s*=.*$")
    section = f"{header_line}\n{key} = {rendered_value}\n"

    match = section_re.search(config_text)
    if not match:
        if config_text and not config_text.endswith("\n"):
            config_text += "\n"
        if config_text and not config_text.endswith("\n\n"):
            config_text += "\n"
        return config_text + section

    body = match.group("body")
    if key_re.search(body):
        new_body = key_re.sub(lambda _: f"{key} = {rendered_value}", body, count=1)
    else:
        new_body = f"{key} = {rendered_value}\n{body}"
    return config_text[: match.start()] + header_line + "\n" + new_body + config_text[match.end() :]


def compat_plugin_cache_root(codex_home: Path) -> Path:
    """Cache root of the computer-use compat plugin.

    Layout owner: `resources/browser_preflight.py` (`OPENAI_BUNDLED_MARKETPLACE`,
    `COMPUTER_USE_PLUGIN_NAME`, `sync_computer_use_compat_plugin`). The
    preflight ships inside the bundle and runs standalone, so it cannot import
    this module; keep the two spellings in sync.
    """
    return codex_home / "plugins" / "cache" / "openai-bundled" / "computer-use"


def compat_plugin_available(codex_home: Path) -> bool:
    """Whether a materialized computer-use compat plugin root exists.

    The browser preflight only materializes the compat root when the payload
    ships the bundled openai-bundled resources (Linux installs). Without it,
    enabling the compat id would leave no active computer-use MCP server, so
    callers fall back to enabling a sky-cua channel id directly.
    """
    return (compat_plugin_cache_root(codex_home) / "latest" / ".mcp.json").exists()


def compat_plugin_target(codex_home: Path) -> str | None:
    """Command the materialized compat plugin launches, or None."""
    mcp_path = compat_plugin_cache_root(codex_home) / "latest" / ".mcp.json"
    try:
        servers = json.loads(mcp_path.read_text(encoding="utf-8"))["mcpServers"]
        command = servers["computer-use"]["command"]
    except (OSError, json.JSONDecodeError, KeyError, TypeError):
        return None
    return command if isinstance(command, str) else None


def compat_plugin_targets_payload(codex_home: Path, payload_root: Path) -> bool:
    """Whether the materialized compat plugin launches this payload's client."""
    expected = str((payload_root / "bin" / "sky-cua-client").resolve())
    return compat_plugin_target(codex_home) == expected


def apply_compat_plugin_enablement(config_text: str) -> str:
    """Apply compat-plugin-first enablement for the codex host.

    Enables `computer-use@openai-bundled` (the only computer-use plugin id the
    Codex Desktop UI detects) and disables the sky-cua channel id. The active
    payload is selected by regenerating the compat plugin root against the
    local cache payload, not by toggling the channel id.
    """
    config_text = set_plugin_enabled(config_text, COMPUTER_USE_COMPAT_PLUGIN_ID, enabled=True)
    config_text = set_plugin_enabled(config_text, PLUGIN_ID, enabled=False)
    return config_text


# Retired sky-cua plugin ids: the old local dev channel (`debug`, now `local`)
# and the retired private-marketplace publish id (`Heliasar`). Either stanza left
# enabled would make Codex launch a second computer-use MCP server alongside the
# active compat/local plugin, violating the single-active-server invariant. This
# is the single source of truth for both the config neutralization below and the
# cache-payload cleanup in the deploy loop. The marketplace cache dir for each id
# is the part after `@` (cache/<marketplace>/sky-cua).
RETIRED_PLUGIN_IDS: tuple[str, ...] = ("sky-cua@debug", "sky-cua@Heliasar")


def disable_retired_channels(config_text: str) -> str:
    """Disable any retired sky-cua channel stanzas present in the config.

    Stanzas absent from the config are left untouched - never synthesized - so
    this no-ops on machines that only ran the live channel. Folding this into
    every ``update_codex_config`` write enforces the single-active-computer-use
    invariant for all of its callers (``install_plugin``, ``deploy_plugin``,
    ``installer``), so an in-place upgrade of a box still carrying a stale
    ``sky-cua@debug``/``sky-cua@Heliasar`` stanza converges to one enabled id
    instead of producing a duplicate computer-use server.
    """
    for plugin_id in RETIRED_PLUGIN_IDS:
        if f'[plugins."{plugin_id}"]' in config_text:
            config_text = set_plugin_enabled(config_text, plugin_id, enabled=False)
    return config_text


def _disabled_skill_entry(skill_root: Path) -> str:
    path = json.dumps(str(skill_root / "SKILL.md"))
    return f"[[skills.config]]\npath = {path}\nenabled = false"


def apply_shared_agent_skill_deduplication(
    config_text: str,
    skills_root: Path,
    *,
    codex_home: Path | None = None,
    enabled_skill_names: tuple[str, ...] = SKY_CUA_SKILLS,
) -> str:
    """Disable shared duplicates and plugin skills for disabled surfaces in Codex.

    sky-cua keeps canonical symlinks under ``~/.agents/skills`` so generic
    agents can discover the same skills. Codex also loads the copies bundled in
    the active plugin, however, which otherwise exposes every sky-cua skill
    twice. Codex canonicalizes path selectors before applying ``skills.config``
    rules, so selectors written against the stable symlink paths continue to
    follow the public sky-cua install root while leaving the plugin-namespaced
    copies enabled.

    Earlier entries are found by their exact text. The BEGIN and END comments
    are only labels: Codex adds new tables above a trailing END comment, so the
    text between them may belong to the user.
    """
    skills_root = skills_root.expanduser()
    home = (codex_home or DEFAULT_CODEX_HOME).expanduser()
    plugin_roots = (installed_plugin_root(home), compat_plugin_cache_root(home) / "latest")

    shared_entries = [_disabled_skill_entry(skills_root / name) for name in SKY_CUA_SKILLS]
    plugin_entries = {
        name: [_disabled_skill_entry(root / "skills" / name) for root in plugin_roots]
        for name in SKY_CUA_SKILLS
    }

    config_text = f"{config_text}\n"

    def spans(entry: str) -> list[tuple[int, int]]:
        # An entry that gained another key is no longer ours, and removing part
        # of it would move that key into the table above.
        table_end = r"(?=\s*(?:#.*\n\s*)*(?:\[|\Z))"
        entry_re = rf"(?m)^{re.escape(entry)}{table_end}\n+"
        return [match.span() for match in re.finditer(entry_re, config_text)]

    managed = [span for entry in shared_entries for span in spans(entry)]
    for entries in plugin_entries.values():
        # The installer writes both paths. Codex saves a user's choice to hide
        # a plugin skill in the same form, but for one path.
        found = [spans(entry) for entry in entries]
        pairs = min(map(len, found))
        managed += [span for group in found for span in group[len(group) - pairs :]]
    for start, end in sorted(managed, reverse=True):
        config_text = config_text[:start] + config_text[end:]

    labels = (
        SHARED_AGENT_SKILL_OVERRIDES_BEGIN,
        SHARED_AGENT_SKILL_OVERRIDES_NOTE,
        SHARED_AGENT_SKILL_OVERRIDES_END,
    )
    label_re = "|".join(map(re.escape, labels))
    config_text = re.sub(rf"(?m)^(?:{label_re})\n+", "", config_text).rstrip()

    entries = shared_entries + [
        entry
        for name in SKY_CUA_SKILLS
        if name not in enabled_skill_names
        for entry in plugin_entries[name]
    ]
    managed_block = "\n".join(
        [
            SHARED_AGENT_SKILL_OVERRIDES_BEGIN,
            SHARED_AGENT_SKILL_OVERRIDES_NOTE,
            *(f"{entry}\n" for entry in entries),
            SHARED_AGENT_SKILL_OVERRIDES_END,
        ]
    )
    result = f"{config_text}\n\n{managed_block}\n" if config_text else f"{managed_block}\n"
    try:
        tomllib.loads(result)
    except tomllib.TOMLDecodeError as error:
        # For example, an inline `config = [...]` under [skills] cannot be extended.
        raise ValueError(
            f"Codex config.toml left unchanged, cannot add skills.config: {error}"
        ) from error
    return result


def apply_browser_companion_enablement(config_text: str, *, enabled: bool) -> str:
    """Project the browser surface onto already-materialized Codex browser plugins.

    The standalone producer exposes Browser as browser@openai-bundled. Do not
    synthesize plugin stanzas here; only converge existing stanzas when the
    sky-cua browser surface is enabled or disabled. The retired browser-use
    plugin stays disabled regardless of surface policy.
    """
    if f'[plugins."{RETIRED_BROWSER_PLUGIN_ID}"]' in config_text:
        config_text = set_plugin_enabled(config_text, RETIRED_BROWSER_PLUGIN_ID, enabled=False)
    for plugin_id in BROWSER_COMPAT_PLUGIN_IDS:
        if f'[plugins."{plugin_id}"]' in config_text:
            config_text = set_plugin_enabled(config_text, plugin_id, enabled=enabled)
    return config_text


def update_codex_config(
    config_path: Path,
    *,
    disable_apps: bool = False,
    fast_service_tier: bool = False,
    plugin_id: str = PLUGIN_ID,
    plugin_enabled: bool = True,
    compat_enablement: bool = False,
    shared_agent_skills_root: Path | None = None,
    enabled_skill_names: tuple[str, ...] = SKY_CUA_SKILLS,
) -> None:
    config_path.parent.mkdir(parents=True, exist_ok=True)
    try:
        config_text = config_path.read_text(encoding="utf-8")
    except FileNotFoundError:
        config_text = ""
    config_text = ensure_plugins_feature_enabled(config_text)
    if disable_apps:
        config_text = ensure_apps_feature_disabled(config_text)
    if fast_service_tier:
        config_text = ensure_fast_mode_enabled(config_text)
        config_text = ensure_fast_service_tier(config_text)
    if compat_enablement:
        # Compat-first mode owns the computer-use plugin toggles; the helper
        # enables the compat id and disables the sky-cua@local channel id, so
        # the per-channel plugin_id/plugin_enabled arguments do not apply.
        config_text = apply_compat_plugin_enablement(config_text)
    else:
        config_text = set_plugin_enabled(config_text, plugin_id, enabled=plugin_enabled)
        if plugin_enabled:
            # Channel-id fallback is the symmetric inverse: exactly one
            # enabled computer-use plugin id, so enabling the channel id turns
            # off a previously enabled compat id (e.g. after a cache wipe
            # removed its root). Disable-only staging calls leave the compat
            # id alone to avoid a transient zero-enabled window mid-deploy.
            config_text = set_plugin_enabled(
                config_text, COMPUTER_USE_COMPAT_PLUGIN_ID, enabled=False
            )
    # Retired channels are neutralized on every write so any caller converges to
    # exactly one enabled computer-use plugin id, even on an in-place upgrade of a
    # box left in the old debug/Heliasar-enabled state.
    config_text = disable_retired_channels(config_text)
    config_text = apply_browser_companion_enablement(
        config_text, enabled="browser-use" in enabled_skill_names
    )
    config_text = apply_shared_agent_skill_deduplication(
        config_text,
        shared_agent_skills_root or (Path.home() / ".agents" / "skills"),
        codex_home=config_path.parent,
        enabled_skill_names=enabled_skill_names,
    )
    config_path.write_text(config_text, encoding="utf-8")
