#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import stat
import sys
import tomllib
from contextlib import suppress
from datetime import UTC, datetime
from pathlib import Path

from _native_browser_projection import (
    NATIVE_BROWSER_PLUGIN_ROOT,
    ValidatedNativeBrowser,
    materialize_native_browser_plugin,
    sync_native_browser_skill,
    validate_native_browser_plugin,
)

OPENAI_BUNDLED_MARKETPLACE = "openai-bundled"
BROWSER_PLUGIN_NAME = "browser"
RETIRED_BROWSER_PLUGIN_NAME = "browser-use"
COMPUTER_USE_PLUGIN_NAME = "computer-use"
DEFAULT_COMPUTER_USE_ENV_VARS = [
    "CODEX_COMPUTER_USE_COSMIC_HELPER",
    "CODEX_HOME",
    "OPENCODE_API_KEY",
    "OPENCODE_ZEN_API_KEY",
    "DBUS_SESSION_BUS_ADDRESS",
    "DESKTOP_SESSION",
    "DISPLAY",
    "SKY_CUA_ADB",
    "SKY_CUA_AGENT_CURSOR",
    "SKY_CUA_AT_SPI_WALK_TIMEOUT_MS",
    "SKY_CUA_BROWSER_CONTROL_MODE",
    "SKY_CUA_BROWSER_EVAL",
    "SKY_CUA_BROWSER_RANKING",
    "SKY_CUA_CODEX_BROWSER_SOCKET_PATH",
    "SKY_CUA_CONFIG_PATH",
    "SKY_CUA_COSMIC_HELPER",
    "SKY_CUA_DESKTOP_REQUEST_DEADLINE_MS",
    "SKY_CUA_INPUT_BACKEND",
    "SKY_CUA_INPUT_HELPER_SOCKET",
    "SKY_CUA_ISOLATED_DESKTOP",
    "SKY_CUA_ISOLATED_DESKTOP_DISPLAY",
    "SKY_CUA_ISOLATED_DESKTOP_LIFECYCLE",
    "SKY_CUA_ISOLATED_DESKTOP_RESOLUTION",
    "SKY_CUA_ISOLATED_DESKTOP_VIEWER",
    "SKY_CUA_ISOLATED_DESKTOP_WINDOW_MANAGER",
    "SKY_CUA_LAYER_SHELL_LAYER",
    "SKY_CUA_LAYER_SHELL_RENDERER",
    "SKY_CUA_MACOS_APP_LAUNCH",
    "SKY_CUA_MODEL_SUPPORTS_IMAGES",
    "SKY_CUA_MODEL_SCREENSHOT_FORMAT",
    "SKY_CUA_MODEL_SCREENSHOT_JPEG_QUALITY",
    "SKY_CUA_MODEL_SCREENSHOT_MAX_HEIGHT",
    "SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH",
    "SKY_CUA_MODEL_SCREENSHOT_WEBP_QUALITY",
    "SKY_CUA_OVERLAY_BACKEND",
    "SKY_CUA_OVERLAY_HIDE_FOR_CAPTURE",
    "SKY_CUA_OVERLAY_HOST_PATH",
    "SKY_CUA_OVERLAY_HOST_TCP_ADDR",
    "SKY_CUA_PHONE",
    "SKY_CUA_PHONE_APPSHOT_TTL_MS",
    "SKY_CUA_PHONE_BACKEND",
    "SKY_CUA_PHONE_CAPABILITY_CACHE_TTL_MS",
    "SKY_CUA_PHONE_COMPANION",
    "SKY_CUA_PHONE_COMPANION_ALLOW_DOWNGRADE",
    "SKY_CUA_PHONE_COMPANION_APK",
    "SKY_CUA_PHONE_COMPANION_APK_SHA256",
    "SKY_CUA_PHONE_COMPANION_AUTO_INSTALL",
    "SKY_CUA_PHONE_COMPANION_CERT_SHA256",
    "SKY_CUA_PHONE_COMPANION_OPERATOR_MODE",
    "SKY_CUA_PHONE_COMPANION_PACKAGE",
    "SKY_CUA_PHONE_DIRECT",
    "SKY_CUA_PHONE_DIRECT_ADVERTISED_ENDPOINT",
    "SKY_CUA_PHONE_DIRECT_ENROLLMENT_TTL_MS",
    "SKY_CUA_PHONE_DIRECT_LISTEN_ADDR",
    "SKY_CUA_PHONE_DIRECT_STATE_PATH",
    "SKY_CUA_PHONE_SCREENSHOT_CURSOR",
    "SKY_CUA_PHONE_SERIAL",
    "SKY_CUA_PHONE_TARGET_MODELS",
    "SKY_CUA_PHONE_V4L2_SINK",
    "SKY_CUA_PHONE_VISIBLE_OVERLAY",
    "SKY_CUA_PHONE_WIRELESS_AUTO_CONNECT",
    "SKY_CUA_PIPEWIRE_CAPTURE_JOIN_TIMEOUT_MS",
    "SKY_CUA_PORTAL_EIS",
    "SKY_CUA_PRESENCE_ENABLED",
    "SKY_CUA_PRESENCE_IDLE_RELEASE_SECS",
    "SKY_CUA_PRESENCE_INHIBIT_LOCK",
    "SKY_CUA_PRESENCE_INHIBIT_SUSPEND",
    "SKY_CUA_PRESENCE_RELOCK",
    "SKY_CUA_PRESENCE_UNLOCK",
    "SKY_CUA_REPO_ROOT",
    "SKY_CUA_SCRCPY",
    "SKY_CUA_SCREENSHOT_CURSOR",
    "SKY_CUA_SERVICE_PATH",
    "SKY_CUA_SERVICE_TCP_ADDR",
    "SKY_CUA_SERVICE_SOCKET_PATH",
    "SKY_CUA_SURFACES",
    "SKY_CUA_VIRTUAL_INPUT_HEIGHT",
    "SKY_CUA_VIRTUAL_INPUT_SCALE",
    "SKY_CUA_VIRTUAL_INPUT_WIDTH",
    "SKY_CUA_VIRTUAL_INPUT_X",
    "SKY_CUA_VIRTUAL_INPUT_Y",
    "SKY_CUA_XKB_LAYOUT",
    "SKY_CUA_XKB_MODEL",
    "SKY_CUA_XKB_OPTIONS",
    "SKY_CUA_XKB_RULES",
    "SKY_CUA_XKB_VARIANT",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "YDOTOOL_SOCKET",
]


def ensure_executable(path: Path) -> None:
    try:
        mode = path.stat().st_mode
        path.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    except FileNotFoundError:
        pass


def make_tree_owner_writable(path: Path) -> None:
    if not path.exists() and not path.is_symlink():
        return
    if path.is_symlink():
        return
    if path.is_file():
        with suppress(OSError):
            mode = path.lstat().st_mode
            path.chmod(mode | stat.S_IRUSR | stat.S_IWUSR)
        return
    for child in path.rglob("*"):
        if child.is_symlink():
            continue
        with suppress(OSError):
            mode = child.lstat().st_mode
            if child.is_dir():
                child.chmod(mode | stat.S_IRUSR | stat.S_IWUSR | stat.S_IXUSR)
            else:
                child.chmod(mode | stat.S_IRUSR | stat.S_IWUSR)
    with suppress(OSError):
        mode = path.stat().st_mode
        path.chmod(mode | stat.S_IRUSR | stat.S_IWUSR | stat.S_IXUSR)


def remove_path(path: Path) -> None:
    if not path.exists() and not path.is_symlink():
        return
    make_tree_owner_writable(path)
    if path.is_symlink() or path.is_file():
        path.unlink()
        return
    if path.is_dir():
        shutil.rmtree(path)


def copytree_replace(source: Path, destination: Path) -> None:
    remove_path(destination)
    shutil.copytree(source, destination)
    make_tree_owner_writable(destination)


def bundled_plugin_version(plugin_root: Path) -> str | None:
    plugin_json = plugin_root / ".codex-plugin" / "plugin.json"
    try:
        version = json.loads(plugin_json.read_text(encoding="utf-8")).get("version")
    except (OSError, json.JSONDecodeError):
        return None
    if not isinstance(version, str) or not version.strip():
        return None
    return version.strip()


def computer_use_env_vars(sky_root: Path) -> list[str]:
    try:
        mcp = json.loads((sky_root / ".mcp.json").read_text(encoding="utf-8"))
        env_vars = mcp["mcpServers"]["computer-use"]["env_vars"]
    except (OSError, KeyError, TypeError, json.JSONDecodeError):
        return DEFAULT_COMPUTER_USE_ENV_VARS
    if not isinstance(env_vars, list) or not all(isinstance(name, str) for name in env_vars):
        return DEFAULT_COMPUTER_USE_ENV_VARS
    return env_vars


def link_or_copy_directory(target: Path, link_path: Path) -> None:
    """Symlink ``link_path`` -> ``target``, falling back to a directory copy.

    Windows refuses symlinks without developer mode or admin, so we fall back
    to a full copy there. The cache layout only needs a navigable directory
    at ``link_path``; readers do not require it to be a symlink.
    """
    if link_path.is_symlink():
        try:
            if link_path.readlink() == target:
                # Already pointing at the right target; avoid replace churn
                # under a running Codex host.
                return
        except OSError:
            pass
    if link_path.exists() and not link_path.is_symlink():
        remove_path(link_path)
    link_path.unlink(missing_ok=True)
    try:
        link_path.symlink_to(target)
    except FileExistsError:
        remove_path(link_path)
        link_path.symlink_to(target)
    except (OSError, NotImplementedError):
        if not target.is_absolute():
            target = (link_path.parent / target).resolve()
        remove_path(link_path)
        shutil.copytree(target, link_path)


def sync_marketplace(source_root: Path, codex_home: Path) -> None:
    source_marketplace = source_root / ".agents" / "plugins" / "marketplace.json"
    if not source_marketplace.exists():
        return
    destination = (
        codex_home
        / ".tmp"
        / "bundled-marketplaces"
        / OPENAI_BUNDLED_MARKETPLACE
        / ".agents"
        / "plugins"
        / "marketplace.json"
    )
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source_marketplace, destination)
    ensure_marketplace_entries(codex_home)


def bind_standalone_browser_mcp(plugin_root: Path) -> None:
    """Bind standalone preflight projections to the runtime owning this preflight."""
    install_root = Path(__file__).resolve().parent.parent
    if not (install_root / "RELEASE.json").is_file():
        return
    mcp_path = plugin_root / ".mcp.json"
    mcp = json.loads(mcp_path.read_text(encoding="utf-8"))
    mcp["mcpServers"]["node_repl"].update(
        command=str(install_root / "bin/node_repl"), cwd=str(install_root)
    )
    mcp_path.write_text(json.dumps(mcp, indent=2) + "\n", encoding="utf-8")


def sync_browser_plugin(
    source_root: Path,
    codex_home: Path,
    *,
    native_browser_root: Path | None = None,
    validated_native: ValidatedNativeBrowser | None = None,
    native_checked: bool = False,
) -> None:
    native_browser = (
        validated_native
        if native_checked
        else validate_native_browser_plugin(
            NATIVE_BROWSER_PLUGIN_ROOT if native_browser_root is None else native_browser_root
        )
    )
    resources = Path(__file__).resolve().parent
    sync_native_browser_skill(
        resources.parent,
        codex_home,
        enabled=native_browser is not None,
        native_browser_root=native_browser.root if native_browser is not None else None,
    )
    if native_browser is not None:
        materialize_native_browser_plugin(
            native_browser,
            codex_home / ".tmp/bundled-marketplaces/openai-bundled/plugins/browser",
        )
        ensure_marketplace_entries(codex_home, plugin_names=(BROWSER_PLUGIN_NAME,))
        return
    source_plugin = source_root / "plugins" / BROWSER_PLUGIN_NAME
    version = bundled_plugin_version(source_plugin)
    if version is None:
        return
    cache_root = codex_home / "plugins" / "cache" / OPENAI_BUNDLED_MARKETPLACE / BROWSER_PLUGIN_NAME
    cache_plugin = cache_root / version
    source_client = source_plugin / "scripts" / "browser-client.mjs"
    cache_client = cache_plugin / "scripts" / "browser-client.mjs"
    if (
        cache_client.exists()
        and source_client.exists()
        and files_equal(source_client, cache_client)
    ):
        bind_standalone_browser_mcp(cache_plugin)
        ensure_cached_plugin_link(cache_root, version)
        ensure_marketplace_plugin_link(codex_home, BROWSER_PLUGIN_NAME, cache_root / "latest")
        ensure_marketplace_entries(codex_home, plugin_names=(BROWSER_PLUGIN_NAME,))
        return
    copytree_replace(source_plugin, cache_plugin)
    bind_standalone_browser_mcp(cache_plugin)
    ensure_cached_plugin_link(cache_root, version)
    ensure_marketplace_plugin_link(codex_home, BROWSER_PLUGIN_NAME, cache_root / "latest")
    ensure_marketplace_entries(codex_home, plugin_names=(BROWSER_PLUGIN_NAME,))


def sky_cua_plugin_root(source_root: Path) -> Path:
    return source_root.parents[2]


def sync_computer_use_compat_plugin(source_root: Path, codex_home: Path) -> None:
    sky_root = sky_cua_plugin_root(source_root)
    sky_manifest_path = sky_root / ".codex-plugin" / "plugin.json"
    try:
        sky_manifest = json.loads(sky_manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return

    version = sky_manifest.get("version")
    if not isinstance(version, str) or not version.strip():
        version = "0.1.0"
    compat_version = f"{version.strip()}-sky-cua"
    cache_root = (
        codex_home / "plugins" / "cache" / OPENAI_BUNDLED_MARKETPLACE / COMPUTER_USE_PLUGIN_NAME
    )
    cache_plugin = cache_root / compat_version

    compat_manifest = {
        "name": COMPUTER_USE_PLUGIN_NAME,
        "version": compat_version,
        "description": "Expose the machine-configured Sky CUA control surfaces through one MCP runtime.",
        "author": sky_manifest.get("author", {"name": "Rebecca Clair"}),
        "homepage": sky_manifest.get("homepage", "https://github.com/becksclair/sky-cua"),
        "repository": sky_manifest.get("repository", "https://github.com/becksclair/sky-cua"),
        "license": sky_manifest.get("license", "MIT"),
        "keywords": ["computer-use", "sky-cua", "mcp", "linux", "wayland"],
        "mcpServers": "./.mcp.json",
        "interface": {
            "displayName": "Computer Use",
            "shortDescription": "Use the configured Sky CUA surfaces",
            "longDescription": (
                "Computer Use hosts the Sky CUA MCP runtime. Desktop, browser,"
                " and phone capabilities are independently projected by machine"
                " configuration, while diagnostics remain available."
            ),
            "developerName": "Rebecca Clair",
            "category": "Productivity",
            "websiteURL": "https://github.com/becksclair/sky-cua",
            "privacyPolicyURL": "https://openai.com/policies/row-privacy-policy/",
            "termsOfServiceURL": "https://openai.com/policies/row-terms-of-use/",
            "logo": "./assets/app-icon.png",
            "defaultPrompt": [
                "Check which Sky CUA capabilities are available",
                "Inspect the currently enabled Sky CUA surfaces",
            ],
            "brandColor": "#0F172A",
            "screenshots": [],
        },
    }
    mcp = {
        "mcpServers": {
            "computer-use": {
                "command": str((sky_root / "bin" / "sky-cua-client").resolve()),
                "args": ["mcp"],
                "env_vars": computer_use_env_vars(sky_root),
                "cwd": str(sky_root.resolve()),
            }
        }
    }
    manifest_text = json.dumps(compat_manifest, indent=2) + "\n"
    mcp_text = json.dumps(mcp, indent=2) + "\n"
    skills_source = sky_root / "skills"

    # Skip the rewrite when the materialized root already matches: removing
    # and recreating the plugin root churns the directory the running Codex
    # host has loaded and can reset per-plugin state such as Computer Use
    # app approvals. Only rewrite when the generated content actually changed.
    if not compat_plugin_root_is_current(cache_plugin, manifest_text, mcp_text, skills_source):
        remove_path(cache_plugin)
        (cache_plugin / ".codex-plugin").mkdir(parents=True, exist_ok=True)
        (cache_plugin / "assets").mkdir(parents=True, exist_ok=True)
        if (sky_root / "assets" / "app-icon.png").exists():
            shutil.copy2(
                sky_root / "assets" / "app-icon.png", cache_plugin / "assets" / "app-icon.png"
            )
        # The compat root is the enabled plugin id, so it must carry the
        # skills the payload ships (docs/runtime/compat-plugin-contract.md
        # layout); the disabled channel plugin no longer provides them.
        if skills_source.is_dir():
            shutil.copytree(skills_source, cache_plugin / "skills")
        (cache_plugin / ".codex-plugin" / "plugin.json").write_text(
            manifest_text,
            encoding="utf-8",
        )
        (cache_plugin / ".mcp.json").write_text(mcp_text, encoding="utf-8")

    latest = cache_root / "latest"
    ensure_cached_plugin_link(cache_root, compat_version)
    ensure_marketplace_plugin_link(codex_home, COMPUTER_USE_PLUGIN_NAME, latest)


def compat_plugin_root_is_current(
    cache_plugin: Path, manifest_text: str, mcp_text: str, skills_source: Path
) -> bool:
    try:
        manifest_current = (cache_plugin / ".codex-plugin" / "plugin.json").read_text(
            encoding="utf-8"
        ) == manifest_text
        mcp_current = (cache_plugin / ".mcp.json").read_text(encoding="utf-8") == mcp_text
    except OSError:
        return False
    skills_current = not skills_source.is_dir() or (cache_plugin / "skills").is_dir()
    return manifest_current and mcp_current and skills_current


def ensure_cached_plugin_link(cache_root: Path, version: str) -> None:
    link_or_copy_directory(Path(version), cache_root / "latest")


def ensure_marketplace_plugin_link(codex_home: Path, plugin_name: str, target: Path) -> None:
    marketplace_root = codex_home / ".tmp" / "bundled-marketplaces" / OPENAI_BUNDLED_MARKETPLACE
    plugin_link = marketplace_root / "plugins" / plugin_name
    plugin_link.parent.mkdir(parents=True, exist_ok=True)
    link_or_copy_directory(target, plugin_link)


def ensure_marketplace_entries(
    codex_home: Path, *, plugin_names: tuple[str, ...] | None = None
) -> None:
    marketplace_path = (
        codex_home
        / ".tmp"
        / "bundled-marketplaces"
        / OPENAI_BUNDLED_MARKETPLACE
        / ".agents"
        / "plugins"
        / "marketplace.json"
    )
    try:
        manifest = json.loads(marketplace_path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        if plugin_names is None:
            return
        manifest = {"name": OPENAI_BUNDLED_MARKETPLACE, "plugins": []}
    except (OSError, json.JSONDecodeError):
        return

    plugins = manifest.setdefault("plugins", [])
    if not isinstance(plugins, list):
        return
    current_plugins = [
        plugin
        for plugin in plugins
        if not isinstance(plugin, dict) or plugin.get("name") != RETIRED_BROWSER_PLUGIN_NAME
    ]
    changed = current_plugins != plugins
    plugins = current_plugins
    manifest["plugins"] = plugins
    existing_names = {plugin.get("name") for plugin in plugins if isinstance(plugin, dict)}
    for plugin_name in (
        (BROWSER_PLUGIN_NAME, COMPUTER_USE_PLUGIN_NAME) if plugin_names is None else plugin_names
    ):
        if (
            plugin_name == BROWSER_PLUGIN_NAME
            and not (
                marketplace_path.parents[2]
                / "plugins"
                / BROWSER_PLUGIN_NAME
                / ".codex-plugin"
                / "plugin.json"
            ).is_file()
        ):
            continue
        if plugin_name in existing_names:
            continue
        plugins.append(local_marketplace_plugin_entry(plugin_name))
        changed = True

    if changed:
        marketplace_path.parent.mkdir(parents=True, exist_ok=True)
        marketplace_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def local_marketplace_plugin_entry(plugin_name: str) -> dict[str, object]:
    return {
        "name": plugin_name,
        "source": {
            "source": "local",
            "path": f"./plugins/{plugin_name}",
        },
        "policy": {
            "installation": "AVAILABLE",
            "authentication": "ON_INSTALL",
        },
        "category": "Productivity",
    }


def files_equal(left: Path, right: Path) -> bool:
    try:
        return left.read_bytes() == right.read_bytes()
    except OSError:
        return False


def toml_string(value: Path | str) -> str:
    return json.dumps(str(value))


def upsert_toml_key(config_text: str, header: str, key: str, rendered_value: str) -> str:
    section_re = re.compile(
        rf"(^\[{re.escape(header)}\]\r?\n)(.*?)(?=^\[|\Z)", re.MULTILINE | re.DOTALL
    )
    match = section_re.search(config_text)
    line = f"{key} = {rendered_value}"
    if match is None:
        separator = "" if not config_text or config_text.endswith("\n") else "\n"
        return f"{config_text}{separator}\n[{header}]\n{line}\n"

    body = match.group(2)
    key_re = re.compile(rf"^{re.escape(key)}\s*=.*$", re.MULTILINE)
    if key_re.search(body):
        new_body = key_re.sub(line, body, count=1)
    else:
        suffix = "" if body.endswith(("\n", "\r\n")) or body == "" else "\n"
        new_body = f"{body}{suffix}{line}\n"
    return config_text[: match.start(2)] + new_body + config_text[match.end(2) :]


def machine_config_path() -> Path | None:
    explicit = os.environ.get("SKY_CUA_CONFIG_PATH")
    if explicit is not None:
        return Path(explicit) if explicit else None
    if sys.platform == "win32":
        appdata = os.environ.get("APPDATA")
        base = Path(appdata) if appdata else None
    else:
        xdg = os.environ.get("XDG_CONFIG_HOME")
        home = os.environ.get("HOME")
        base = Path(xdg) if xdg else (Path(home) / ".config" if home else None)
    return None if base is None else base / "sky-cua" / "sky-cua.toml"


def durable_browser_surface_enabled() -> bool:
    """Read only durable browser policy; transient SKY_CUA_SURFACES is ignored."""
    path = machine_config_path()
    if path is None or not path.exists():
        return True
    try:
        parsed = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise ValueError(
            f"cannot read durable sky-cua surface policy from {path}: {error}"
        ) from error
    surfaces = parsed.get("surfaces", {})
    if not isinstance(surfaces, dict):
        raise ValueError(f"[surfaces] must be a TOML table in {path}")
    known_surfaces = {"desktop", "browser", "phone"}
    unknown_surfaces = set(surfaces) - known_surfaces
    if unknown_surfaces:
        raise ValueError(
            f"unknown [surfaces] key(s) in {path}: {', '.join(sorted(unknown_surfaces))}"
        )
    enabled = surfaces.get("browser", True)
    if not isinstance(enabled, bool):
        raise ValueError(f"[surfaces].browser must be boolean in {path}")
    return enabled


def update_codex_config(
    codex_home: Path, *, browser_only: bool = False, browser_surface_enabled: bool | None = None
) -> None:
    config_path = codex_home / "config.toml"
    try:
        config_text = config_path.read_text(encoding="utf-8")
    except FileNotFoundError:
        config_text = ""

    original_config = config_text
    if browser_surface_enabled is None:
        browser_surface_enabled = durable_browser_surface_enabled()
    materialize_plugins = not browser_only or browser_surface_enabled
    marketplace_root = codex_home / ".tmp" / "bundled-marketplaces" / OPENAI_BUNDLED_MARKETPLACE
    if materialize_plugins:
        config_text = upsert_toml_key(config_text, "features", "plugins", "true")
        config_text = upsert_toml_key(
            config_text,
            f"marketplaces.{OPENAI_BUNDLED_MARKETPLACE}",
            "last_updated",
            toml_string(
                datetime.now(UTC).replace(microsecond=0).isoformat().replace("+00:00", "Z")
            ),
        )
        config_text = upsert_toml_key(
            config_text,
            f"marketplaces.{OPENAI_BUNDLED_MARKETPLACE}",
            "source_type",
            '"local"',
        )
        config_text = upsert_toml_key(
            config_text,
            f"marketplaces.{OPENAI_BUNDLED_MARKETPLACE}",
            "source",
            toml_string(marketplace_root),
        )
    browser_enabled = "true" if browser_surface_enabled else "false"
    browser_header = f'plugins."{BROWSER_PLUGIN_NAME}@{OPENAI_BUNDLED_MARKETPLACE}"'
    browser_ready = (
        marketplace_root / "plugins" / BROWSER_PLUGIN_NAME / ".codex-plugin" / "plugin.json"
    ).is_file()
    if (materialize_plugins and browser_ready) or f"[{browser_header}]" in config_text:
        config_text = upsert_toml_key(config_text, browser_header, "enabled", browser_enabled)
    retired_header = f'plugins."{RETIRED_BROWSER_PLUGIN_NAME}@{OPENAI_BUNDLED_MARKETPLACE}"'
    if f"[{retired_header}]" in config_text:
        config_text = upsert_toml_key(config_text, retired_header, "enabled", "false")
    # Codex Desktop detects Computer Use plugins by the built-in plugin name
    # "computer-use", so the compat plugin id is the single enabled
    # computer-use plugin. The sky-cua channel ids stay disabled; the active
    # payload is whichever one the compat root's .mcp.json points at. Only
    # enable the id when the compat root actually materialized — the sync can
    # skip silently on an unreadable payload manifest, and enabling a ghost
    # plugin would leave the host with no working computer-use server.
    compat_ready = (
        codex_home
        / "plugins"
        / "cache"
        / OPENAI_BUNDLED_MARKETPLACE
        / COMPUTER_USE_PLUGIN_NAME
        / "latest"
        / ".mcp.json"
    ).exists()
    if not browser_only:
        config_text = upsert_toml_key(
            config_text,
            f'plugins."{COMPUTER_USE_PLUGIN_NAME}@{OPENAI_BUNDLED_MARKETPLACE}"',
            "enabled",
            "true" if compat_ready else "false",
        )
    if config_text == original_config:
        return
    config_path.parent.mkdir(parents=True, exist_ok=True)
    config_path.write_text(config_text, encoding="utf-8")


def default_source_root() -> Path:
    return Path(__file__).resolve().parent / "plugins" / "openai-bundled"


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Sync Browser and Computer Use plugins for sky-cua preflight."
    )
    parser.add_argument(
        "--codex-home",
        type=Path,
        default=Path.home() / ".codex",
        help="Codex home directory to update (default: ~/.codex).",
    )
    parser.add_argument(
        "--source-root",
        type=Path,
        default=default_source_root(),
        help="Bundled openai-bundled resource root to sync from.",
    )
    args = parser.parse_args()

    source_root = args.source_root.resolve()
    has_marketplace = (source_root / ".agents" / "plugins" / "marketplace.json").exists()
    browser_enabled = durable_browser_surface_enabled()
    native_browser = (
        validate_native_browser_plugin(NATIVE_BROWSER_PLUGIN_ROOT) if browser_enabled else None
    )
    if not browser_enabled or native_browser is None:
        sync_native_browser_skill(
            Path(__file__).resolve().parent.parent, args.codex_home, enabled=False
        )
    browser_fallback = (
        source_root / "plugins" / BROWSER_PLUGIN_NAME / ".codex-plugin/plugin.json"
    ).is_file()
    if browser_enabled and not has_marketplace and native_browser is None and not browser_fallback:
        print(f"browser_preflight=skipped missing_source={source_root}")
        return 0

    if has_marketplace:
        sync_marketplace(source_root, args.codex_home)
    if browser_enabled:
        sync_browser_plugin(
            source_root, args.codex_home, validated_native=native_browser, native_checked=True
        )
    if has_marketplace:
        sync_computer_use_compat_plugin(source_root, args.codex_home)
    update_codex_config(
        args.codex_home, browser_only=not has_marketplace, browser_surface_enabled=browser_enabled
    )
    print("browser_preflight=ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
