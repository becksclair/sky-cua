#!/usr/bin/env python3
"""Probe the sky-cua MCP tool surface through real stdio transport.

The probe is intentionally small and host-safe: it verifies advertised tools,
grouped response envelopes, and degraded-but-structured status branches
without needing a particular desktop app, browser tab, or attached Android
device.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from _plugin_bundle import DEFAULT_CODEX_HOME, installed_plugin_root

REPO_ROOT = Path(__file__).resolve().parents[1]
DEV_CLIENT = REPO_ROOT / "bin" / "sky-cua-client"

SHARED_TOOLS = frozenset({"doctor", "status", "list_resources", "observe"})
# desktop_launch_app contracts: the Linux isolated desktop takes command/args;
# macOS withdraws the tool unless `macos_app_launch = true` and then accepts
# only bundle_id.
LAUNCH_SURFACES = ("linux-isolated", "macos-off", "macos-on")
DESKTOP_TOOLS = frozenset(
    {
        "capture_desktop",
        "setup_desktop",
        "session_presence",
        "activate_window",
        "desktop_pointer",
        "desktop_keyboard",
        "desktop_action",
        "desktop_launch_app",
        "desktop_scroll",
        "desktop_semantic",
        "desktop_set_value",
        "desktop_toggle",
    }
)
BROWSER_TOOLS = frozenset(
    {
        "browser_claim_tab",
        "browser_input",
        "browser_navigate",
        "browser_open",
        "browser_scroll",
    }
)
PHONE_TOOLS = frozenset(
    {
        "phone_connection",
        "phone_pair_wireless",
        "phone_setup",
        "phone_app_force_stop",
        "phone_pointer",
        "phone_keyboard",
        "phone_node_action",
        "phone_global_action",
        "phone_key_event",
        "phone_app_action",
        "phone_app_install",
        "phone_notification_action",
        "phone_notification_reply",
        "phone_notifications",
        "phone_accessibility_tree",
        "phone_content",
        "phone_clipboard",
        "phone_editor",
        "phone_camera",
        "phone_storage",
    }
)
SURFACE_NAMES = frozenset({"desktop", "browser", "phone"})
GROUPED_TOOLS = frozenset(
    set(SHARED_TOOLS)
    | set(DESKTOP_TOOLS)
    | set(BROWSER_TOOLS)
    | set(PHONE_TOOLS)
    | {"capture_screen"}
)


class ProbeFailure(Exception):
    """Raised when the MCP surface violates the requested contract."""


@dataclass(frozen=True)
class ProbeStep:
    status: str
    name: str
    detail: str = ""


def step_pass(name: str, detail: str = "") -> ProbeStep:
    return ProbeStep("PASS", name, detail)


def format_step(step: ProbeStep) -> str:
    if step.detail:
        return f"{step.status} {step.name} {step.detail}"
    return f"{step.status} {step.name}"


def tool_names(tools: Iterable[dict[str, Any]]) -> set[str]:
    names: set[str] = set()
    for tool in tools:
        name = tool.get("name")
        if isinstance(name, str):
            names.add(name)
    return names


def default_launch_surface() -> str:
    return "macos-off" if sys.platform == "darwin" else "linux-isolated"


def require_exact_grouped_tools(
    names: set[str],
    surfaces: frozenset[str] = SURFACE_NAMES,
    launch_surface: str = "linux-isolated",
) -> None:
    expected = {"doctor"}
    if surfaces:
        expected.update(SHARED_TOOLS - {"doctor"})
    if "desktop" in surfaces:
        expected.update(DESKTOP_TOOLS)
        if launch_surface == "macos-off":
            expected.discard("desktop_launch_app")
    if "browser" in surfaces:
        expected.update(BROWSER_TOOLS)
    if "phone" in surfaces:
        expected.update(PHONE_TOOLS)
    if surfaces.intersection({"browser", "phone"}):
        expected.add("capture_screen")
    missing = sorted(expected - names)
    extra = sorted(names - expected)
    if missing or extra:
        details = []
        if missing:
            details.append(f"missing={missing!r}")
        if extra:
            details.append(f"extra={extra!r}")
        raise ProbeFailure("tools/list does not match grouped surface: " + " ".join(details))


def require_projected_shared_shapes(
    tools: Iterable[dict[str, Any]], surfaces: frozenset[str]
) -> None:
    by_name = {
        tool["name"]: tool
        for tool in tools
        if isinstance(tool, dict) and isinstance(tool.get("name"), str)
    }
    if not surfaces:
        if set(by_name) != {"doctor"}:
            raise ProbeFailure(f"all-disabled policy must advertise only doctor: {set(by_name)!r}")
        return

    expected_surfaces = [name for name in ("desktop", "browser", "phone") if name in surfaces]
    for tool_name in ("list_resources", "observe"):
        schema = _tool_schema(by_name, tool_name)
        enum = _properties(schema).get("surface", {}).get("enum")
        if enum != expected_surfaces:
            raise ProbeFailure(
                f"{tool_name} surface enum mismatch: expected {expected_surfaces!r}, got {enum!r}"
            )

    expected_components: list[str] = []
    if "browser" in surfaces:
        expected_components.append("browser")
    if "phone" in surfaces:
        expected_components.extend(["phone", "phone_companion"])
    if "desktop" in surfaces:
        expected_components.append("session_presence")
    status_enum = _properties(_tool_schema(by_name, "status")).get("component", {}).get("enum")
    if status_enum != expected_components:
        raise ProbeFailure(
            f"status component enum mismatch: expected {expected_components!r}, got {status_enum!r}"
        )

    if surfaces.intersection({"browser", "phone"}):
        expected_capture = [name for name in ("browser", "phone") if name in surfaces]
        capture_enum = (
            _properties(_tool_schema(by_name, "capture_screen")).get("surface", {}).get("enum")
        )
        if capture_enum != expected_capture:
            raise ProbeFailure(
                f"capture_screen surface enum mismatch: expected {expected_capture!r}, got {capture_enum!r}"
            )
    elif "capture_screen" in by_name:
        raise ProbeFailure("desktop-only surface must not advertise capture_screen")


def require_no_top_level_composition(tools: Iterable[dict[str, Any]]) -> None:
    """Every advertised inputSchema must be flat at the top level.

    Top-level allOf/oneOf/anyOf/not on an advertised inputSchema is exactly what
    makes the Anthropic Messages API / Claude Code drop the tool. The rich
    per-branch constraints live in a separate, non-advertised validation schema
    and stay enforced at runtime.
    """
    for tool in tools:
        name = tool.get("name")
        if not isinstance(name, str):
            continue
        schema = tool.get("inputSchema")
        if not isinstance(schema, dict):
            continue
        for keyword in ("allOf", "oneOf", "anyOf", "not"):
            if keyword in schema:
                raise ProbeFailure(f"{name} inputSchema must not advertise top-level {keyword}")


def require_grouped_action_shape(
    tools: Iterable[dict[str, Any]], launch_surface: str = "linux-isolated"
) -> None:
    by_name: dict[str, dict[str, Any]] = {}
    for tool in tools:
        name = tool.get("name")
        if isinstance(name, str):
            by_name[name] = tool
    doctor = by_name.get("doctor")
    if not isinstance(doctor, dict):
        raise ProbeFailure("tools/list omitted doctor")
    doctor_annotations = doctor.get("annotations")
    if (
        not isinstance(doctor_annotations, dict)
        or doctor_annotations.get("readOnlyHint") is not True
    ):
        raise ProbeFailure(f"doctor must be read-only diagnostics: {doctor!r}")

    pointer = _tool_schema(by_name, "desktop_pointer")
    pointer_description = str(by_name["desktop_pointer"].get("description", "")).lower()
    if "do not call with only operation" not in pointer_description:
        raise ProbeFailure("desktop_pointer description must reject operation-only calls")
    pointer_props = _properties(pointer)
    for field in ("x", "y"):
        if field not in pointer_props:
            raise ProbeFailure(f"desktop_pointer must advertise {field} coordinate")

    action = _tool_schema(by_name, "desktop_action")
    action_description = str(by_name["desktop_action"].get("description", "")).lower()
    if "do not call with only operation" not in action_description:
        raise ProbeFailure("desktop_action description must reject operation-only calls")
    action_props = _properties(action)
    if not any(
        field in action_props
        for field in ("element_index", "element_identifier", "name", "action_name", "text")
    ):
        raise ProbeFailure("desktop_action must advertise a concrete selector field")

    keyboard = _tool_schema(by_name, "desktop_keyboard")
    keyboard_props = _properties(keyboard)
    for field in ("key", "text"):
        if field not in keyboard_props:
            raise ProbeFailure(f"desktop_keyboard must advertise {field}")

    require_hardened_schema_shape(by_name, launch_surface)


def require_hardened_schema_shape(
    by_name: dict[str, dict[str, Any]], launch_surface: str = "linux-isolated"
) -> None:
    status_props = _properties(_tool_schema(by_name, "status"))
    if "refresh_devices" not in status_props:
        raise ProbeFailure("status must expose refresh_devices")
    if "session_id" not in status_props:
        raise ProbeFailure("status must expose session_id")

    browser_input = _tool_schema(by_name, "browser_input")
    browser_scroll = _tool_schema(by_name, "browser_scroll")
    for name, schema in [("browser_input", browser_input), ("browser_scroll", browser_scroll)]:
        if "wait_for_arrival" in _properties(schema):
            raise ProbeFailure(f"{name} must not expose wait_for_arrival")

    browser_open = _tool_schema(by_name, "browser_open")
    if not _optional_url_schema_accepts_only_http_about_or_absent(
        _properties(browser_open).get("url", {})
    ):
        raise ProbeFailure(
            "browser_open URL schema must allow only anchored HTTP/about:blank or absent sentinels"
        )

    phone_pointer_props = _properties(_tool_schema(by_name, "phone_pointer"))
    for field in (
        "session_id",
        "x",
        "y",
        "start_x",
        "start_y",
        "end_x",
        "end_y",
        "phone_snapshot_id",
    ):
        if field not in phone_pointer_props:
            raise ProbeFailure(f"phone_pointer must advertise {field}")

    observe_backend = _properties(_tool_schema(by_name, "observe")).get("backend", {})
    capture_backend = _properties(_tool_schema(by_name, "capture_screen")).get("backend", {})
    connect_backend = _properties(_tool_schema(by_name, "phone_connection")).get("backend", {})
    for name, backend in [("observe", observe_backend), ("capture_screen", capture_backend)]:
        enum = _schema_enum_values(backend)
        if not isinstance(enum, list) or "none" in enum or "scrcpy" in enum:
            raise ProbeFailure(f"{name} backend request enum must exclude none and scrcpy")
    connect_enum = _schema_enum_values(connect_backend)
    if not isinstance(connect_enum, list) or "none" in connect_enum:
        raise ProbeFailure("phone_connection backend request enum must exclude none")
    if "session_id" not in _properties(_tool_schema(by_name, "phone_connection")):
        raise ProbeFailure("phone_connection must advertise session_id")

    desktop_capture = _tool_schema(by_name, "capture_desktop")
    desktop_capture_props = _properties(desktop_capture)
    for name in ["display_id", "display_name"]:
        if not _string_schema_branch_has_min_length(desktop_capture_props.get(name), 1):
            raise ProbeFailure(f"capture_desktop {name} must reject empty strings")
    for name in ["window_id", "display_id"]:
        if name not in desktop_capture_props:
            raise ProbeFailure(f"capture_desktop must advertise {name} selector")
    if "capture_all_displays" in desktop_capture_props:
        raise ProbeFailure("capture_desktop must not advertise capture_all_displays")

    desktop_scroll_props = _properties(_tool_schema(by_name, "desktop_scroll"))
    if "pages" not in desktop_scroll_props or desktop_scroll_props["pages"].get("minimum") != 1:
        raise ProbeFailure("desktop_scroll must expose positive pages")
    if "steps" in desktop_scroll_props or "delta_y" in desktop_scroll_props:
        raise ProbeFailure("desktop_scroll must not expose legacy magnitude fields")

    if launch_surface == "macos-on":
        require_macos_launch_shape(by_name)
    elif launch_surface == "linux-isolated":
        require_isolated_launch_shape(by_name)

    install_props = _properties(_tool_schema(by_name, "phone_app_install"))
    if "apk_path" in install_props:
        raise ProbeFailure("phone_app_install must not expose apk_path alias")
    install_required = _tool_schema(by_name, "phone_app_install").get("required")
    if install_required != ["appshot_id"]:
        raise ProbeFailure("phone_app_install must advertise the AppShot action fence")
    for field in ("session_id", "apk_paths"):
        if field not in install_props:
            raise ProbeFailure(f"phone_app_install must advertise {field}")
    if "activity" in _properties(_tool_schema(by_name, "phone_app_action")):
        raise ProbeFailure("phone_app_action must not expose activity")

    for name in ["phone_setup", "phone_app_force_stop"]:
        annotations = by_name[name].get("annotations")
        if (
            not isinstance(annotations, dict)
            or annotations.get("destructiveHint") is not True
            or annotations.get("idempotentHint") is not True
        ):
            raise ProbeFailure(f"{name} must be destructive and idempotent")


def require_isolated_launch_shape(by_name: dict[str, dict[str, Any]]) -> None:
    launch_app = _tool_schema(by_name, "desktop_launch_app")
    launch_app_description = str(by_name["desktop_launch_app"].get("description", ""))
    if "private isolated desktop" not in launch_app_description:
        raise ProbeFailure("desktop_launch_app description must state isolated-desktop scope")
    launch_app_props = _properties(launch_app)
    if not _required_string_schema_rejects_empty(launch_app_props.get("command")):
        raise ProbeFailure("desktop_launch_app command must reject empty strings")
    args_schema = launch_app_props.get("args")
    if not isinstance(args_schema, dict) or args_schema.get("type") != "array":
        raise ProbeFailure("desktop_launch_app args must be an array")
    args_items = args_schema.get("items")
    if not _required_string_schema_rejects_empty(args_items):
        raise ProbeFailure("desktop_launch_app args items must reject empty strings")
    if launch_app.get("required") != ["command"]:
        raise ProbeFailure("desktop_launch_app must require command")


def require_macos_launch_shape(by_name: dict[str, dict[str, Any]]) -> None:
    launch_app = _tool_schema(by_name, "desktop_launch_app")
    props = _properties(launch_app)
    if set(props) != {"bundle_id"}:
        raise ProbeFailure(
            f"macOS desktop_launch_app must advertise only bundle_id, got {sorted(props)!r}"
        )
    if launch_app.get("required") != ["bundle_id"]:
        raise ProbeFailure("macOS desktop_launch_app must require bundle_id")
    if launch_app.get("additionalProperties") is not False:
        raise ProbeFailure("macOS desktop_launch_app must reject unknown fields")
    if not isinstance(props["bundle_id"].get("pattern"), str):
        raise ProbeFailure("macOS desktop_launch_app bundle_id must carry a pattern")


def disabled_tool_payload(result: dict[str, Any], *, tool: str, code: str) -> dict[str, Any]:
    if result.get("isError") is not True:
        raise ProbeFailure(f"{tool} withdrawn call did not set isError: {result!r}")
    payload = result.get("structuredContent")
    if not isinstance(payload, dict) or payload.get("code") != code:
        raise ProbeFailure(f"{tool} withdrawn call returned wrong error: {result!r}")
    return payload


def _tool_schema(by_name: dict[str, dict[str, Any]], name: str) -> dict[str, Any]:
    tool = by_name.get(name)
    if not isinstance(tool, dict):
        raise ProbeFailure(f"tools/list omitted {name}")
    schema = tool.get("inputSchema")
    if not isinstance(schema, dict):
        raise ProbeFailure(f"{name} omitted object inputSchema")
    return schema


def _properties(schema: dict[str, Any]) -> dict[str, Any]:
    properties = schema.get("properties")
    if isinstance(properties, dict):
        return properties
    return {}


def _optional_url_schema_accepts_only_http_about_or_absent(schema: object) -> bool:
    if not isinstance(schema, dict):
        return False
    any_of = schema.get("anyOf")
    if not isinstance(any_of, list):
        return schema.get("pattern") == r"^(https?://[^\s]+|about:blank)$"
    has_url_pattern = any(
        isinstance(entry, dict)
        and entry.get("type") == "string"
        and entry.get("pattern") == r"^(https?://[^\s]+|about:blank)$"
        for entry in any_of
    )
    has_empty = any(
        isinstance(entry, dict) and entry.get("type") == "string" and entry.get("const") == ""
        for entry in any_of
    )
    has_null = any(isinstance(entry, dict) and entry.get("type") == "null" for entry in any_of)
    return has_url_pattern and has_empty and has_null


def _string_schema_branch_has_min_length(schema: object, min_length: int) -> bool:
    if not isinstance(schema, dict):
        return False
    if schema.get("type") == "string" and schema.get("minLength") == min_length:
        return True
    any_of = schema.get("anyOf")
    if isinstance(any_of, list):
        return any(_string_schema_branch_has_min_length(entry, min_length) for entry in any_of)
    return False


def _required_string_schema_rejects_empty(schema: object) -> bool:
    if not isinstance(schema, dict):
        return False
    any_of = schema.get("anyOf")
    if isinstance(any_of, list):
        return bool(any_of) and all(
            _required_string_schema_rejects_empty(entry) for entry in any_of
        )
    if schema.get("type") != "string":
        return False
    if "const" in schema:
        const = schema.get("const")
        return isinstance(const, str) and const != ""
    enum = schema.get("enum")
    if isinstance(enum, list):
        return bool(enum) and all(isinstance(value, str) and value != "" for value in enum)
    min_length = schema.get("minLength")
    return isinstance(min_length, int) and min_length >= 1


def _schema_enum_values(schema: object) -> list[Any] | None:
    if not isinstance(schema, dict):
        return None
    enum = schema.get("enum")
    if isinstance(enum, list):
        return enum
    any_of = schema.get("anyOf")
    if isinstance(any_of, list):
        for entry in any_of:
            if isinstance(entry, dict) and isinstance(entry.get("enum"), list):
                return entry["enum"]
    return None


def grouped_payload(result: dict[str, Any], *, tool: str, branch: str) -> dict[str, Any]:
    payload = result.get("structuredContent")
    if not isinstance(payload, dict):
        raise ProbeFailure(f"{tool} returned no grouped structuredContent: {result!r}")
    expected = {
        "tool": tool,
        "branch": branch,
    }
    for key, value in expected.items():
        if payload.get(key) != value:
            raise ProbeFailure(
                f"{tool} grouped envelope has wrong {key}: "
                f"expected {value!r}, got {payload.get(key)!r}"
            )
    if not isinstance(payload.get("result"), dict):
        raise ProbeFailure(f"{tool} grouped envelope omitted result map: {payload!r}")
    return payload


def grouped_error_payload(
    result: dict[str, Any], *, tool: str, code: str, branch: str | None = None
) -> dict[str, Any]:
    if result.get("isError") is not True:
        raise ProbeFailure(f"{tool} invalid branch did not set isError: {result!r}")
    payload = result.get("structuredContent")
    if not isinstance(payload, dict):
        raise ProbeFailure(f"{tool} invalid branch returned no structuredContent: {result!r}")
    if payload.get("tool") != tool:
        raise ProbeFailure(f"{tool} invalid branch returned wrong grouped identity: {payload!r}")
    if payload.get("branch") != branch:
        raise ProbeFailure(
            f"{tool} invalid branch returned wrong branch: "
            f"expected {branch!r}, got {payload.get('branch')!r}; payload={payload!r}"
        )
    error = payload.get("error")
    if branch is not None and not isinstance(error, dict):
        error = payload.get("result")
    if not isinstance(error, dict) or error.get("code") != code:
        raise ProbeFailure(f"{tool} invalid branch returned wrong error code: {payload!r}")
    return payload


def resolve_client(installed: bool, codex_home: Path) -> Path:
    client = (
        installed_plugin_root(codex_home.expanduser().resolve()) / "bin" / "sky-cua-client"
        if installed
        else DEV_CLIENT
    )
    if not client.exists():
        raise FileNotFoundError(f"MCP client binary not found: {client}")
    return client


def make_client(
    *,
    installed: bool,
    phone_enabled: bool,
    codex_home: Path,
    surfaces: frozenset[str],
    launch_surface: str = "linux-isolated",
    config_dir: Path | None = None,
) -> McpClient:
    env = dict(os.environ)
    if launch_surface == "macos-off":
        # The process veto forces the default-off surface even when this
        # machine has opted in.
        env["SKY_CUA_MACOS_APP_LAUNCH"] = "0"
    elif launch_surface == "macos-on":
        if config_dir is None:
            raise ValueError("macos-on needs a private config directory")
        config = config_dir / "sky-cua.toml"
        config.write_text("macos_app_launch = true\n", encoding="utf-8")
        env["SKY_CUA_CONFIG_PATH"] = str(config)
        env.pop("SKY_CUA_MACOS_APP_LAUNCH", None)
        # A shared service started with another config is refused at startup,
        # so this probe runs its own service on private sockets.
        runtime = private_runtime(config_dir)
        runtime.mkdir(mode=0o700, exist_ok=True)
        env["XDG_RUNTIME_DIR"] = str(runtime)
        env["SKY_CUA_SERVICE_SOCKET_PATH"] = str(runtime / "service.sock")
        env.pop("SKY_CUA_CODEX_BROWSER_SOCKET_PATH", None)
    env.pop("SKY_CUA_MCP_TOOL_PROFILE", None)
    env.setdefault("SKY_CUA_MODEL_SUPPORTS_IMAGES", "false")
    env["SKY_CUA_ISOLATED_DESKTOP"] = "0"
    env["SKY_CUA_SURFACES"] = ",".join(sorted(surfaces)) if surfaces else ""
    if not surfaces:
        # The runtime deliberately rejects an empty env allowlist; use a tiny
        # temporary config for the all-disabled probe instead of widening it.
        env.pop("SKY_CUA_SURFACES")
    if phone_enabled:
        env.setdefault("SKY_CUA_PHONE", "1")
    return McpClient(
        [str(resolve_client(installed, codex_home)), "mcp"],
        base_env=env,
        client_name="mcp-tool-surface-probe",
    )


def private_runtime(config_dir: Path) -> Path:
    return config_dir / "run"


def stop_private_service(config_dir: Path) -> None:
    """Stops the service this probe started on its private socket, if any."""
    socket_path = private_runtime(config_dir) / "service.sock"
    if not socket_path.exists() or shutil.which("lsof") is None:
        return
    listing = subprocess.run(
        ["lsof", "-t", str(socket_path)], capture_output=True, text=True, timeout=10, check=False
    )
    for line in listing.stdout.split():
        if line.isdigit() and int(line) != os.getpid():
            with contextlib.suppress(ProcessLookupError):
                os.kill(int(line), signal.SIGTERM)


def probe_grouped(
    *,
    installed: bool,
    phone_enabled: bool,
    codex_home: Path,
    surfaces: frozenset[str],
    launch_surface: str = "linux-isolated",
) -> list[ProbeStep]:
    steps: list[ProbeStep] = []
    config_dir = tempfile.TemporaryDirectory(prefix="sky-cua-probe-")
    client = make_client(
        installed=installed,
        phone_enabled=phone_enabled,
        codex_home=codex_home,
        surfaces=surfaces,
        launch_surface=launch_surface,
        config_dir=Path(config_dir.name),
    )
    try:
        client.initialize()
        tools = client.tools_list()
        names = tool_names(tools)
        require_exact_grouped_tools(names, surfaces, launch_surface)
        require_no_top_level_composition(tools)
        require_projected_shared_shapes(tools, surfaces)
        if surfaces == SURFACE_NAMES:
            require_grouped_action_shape(tools, launch_surface)
        steps.append(step_pass("grouped.tools_list", f"tools={len(names)}"))

        invalid_cases = [
            (10, "status", {"component": "__invalid__"}),
            (11, "doctor", {"unexpected": True}),
            (
                12,
                "browser_input",
                {"operation": "type_text", "tab_id": "tab-1", "text": "hello", "x": 1, "y": 1},
            ),
            (
                13,
                "phone_pointer",
                {"operation": "tap", "session_id": "phone-1", "x": 1, "y": 1},
            ),
            (14, "desktop_launch_app", {"command": "true"}),
        ]
        invalid_cases = [case for case in invalid_cases if case[1] in names]
        isolated_launch = launch_surface == "linux-isolated"
        for request_id, tool, arguments in invalid_cases:
            invalid = client.tools_call(request_id, tool, arguments)
            launch = tool == "desktop_launch_app" and isolated_launch
            expected_code = "IsolatedDesktopRequired" if launch else "InvalidRequest"
            expected_branch = "default" if launch else None
            grouped_error_payload(invalid, tool=tool, code=expected_code, branch=expected_branch)
        steps.append(step_pass("grouped.invalid_branch", f"cases={len(invalid_cases)}"))
        if launch_surface == "macos-off" and "desktop" in surfaces:
            withdrawn = client.tools_call(
                15, "desktop_launch_app", {"bundle_id": "com.apple.TextEdit"}
            )
            disabled_tool_payload(
                withdrawn, tool="desktop_launch_app", code="MacosAppLaunchDisabled"
            )
            steps.append(step_pass("grouped.desktop_launch_app.withdrawn", "macos_app_launch=off"))

        live_cases = [
            (20, "status", {"component": "browser"}, "browser", "browser"),
            (21, "status", {"component": "phone"}, "phone", "phone"),
            (22, "status", {"component": "session_presence"}, "session_presence", "desktop"),
            (
                23,
                "list_resources",
                {"surface": "desktop", "resource": "apps"},
                "desktop/apps",
                "desktop",
            ),
            (
                24,
                "list_resources",
                {"surface": "phone", "resource": "devices"},
                "phone/devices",
                "phone",
            ),
        ]
        for request_id, tool, arguments, branch, surface in live_cases:
            if surface not in surfaces:
                continue
            result = client.tools_call(request_id, tool, arguments)
            grouped_payload(result, tool=tool, branch=branch)
            result_error = result.get("isError") is True
            steps.append(
                step_pass(
                    f"grouped.{tool}.{branch.replace('/', '_')}",
                    f"result_error={str(result_error).lower()}",
                )
            )

    finally:
        client.close()
        if launch_surface == "macos-on":
            stop_private_service(Path(config_dir.name))
        config_dir.cleanup()
    return steps


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--installed",
        action="store_true",
        help="Probe the deployed Codex plugin cache payload instead of bin/sky-cua-client.",
    )
    parser.add_argument(
        "--codex-home",
        type=Path,
        default=DEFAULT_CODEX_HOME,
        help=f"Codex home for --installed resolution (default: {DEFAULT_CODEX_HOME}).",
    )
    parser.add_argument(
        "--no-phone",
        action="store_true",
        help="Do not set SKY_CUA_PHONE=1 for the probe process.",
    )
    parser.add_argument(
        "--surfaces",
        default="desktop,browser,phone",
        help="Comma-separated MCP surface allowlist: desktop,browser,phone.",
    )
    parser.add_argument(
        "--launch-surface",
        choices=LAUNCH_SURFACES,
        default=default_launch_surface(),
        help="desktop_launch_app contract to expect (default: macos-off on macOS, "
        "linux-isolated elsewhere). macos-on uses a private config with the opt-in.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit the result as JSON instead of PASS lines.",
    )
    return parser


def parse_surfaces(value: str) -> frozenset[str]:
    parts = frozenset(part.strip() for part in value.split(",") if part.strip())
    unknown = parts - SURFACE_NAMES
    if not parts or unknown:
        raise ValueError(
            f"--surfaces must contain one or more of desktop,browser,phone; unknown={sorted(unknown)!r}"
        )
    return parts


def run(
    *,
    installed: bool,
    phone_enabled: bool,
    codex_home: Path = DEFAULT_CODEX_HOME,
    surfaces: frozenset[str] = SURFACE_NAMES,
    launch_surface: str | None = None,
) -> list[ProbeStep]:
    return probe_grouped(
        installed=installed,
        phone_enabled=phone_enabled,
        codex_home=codex_home,
        surfaces=surfaces,
        launch_surface=launch_surface or default_launch_surface(),
    )


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    steps = run(
        installed=bool(args.installed),
        phone_enabled=not args.no_phone,
        codex_home=args.codex_home,
        surfaces=parse_surfaces(args.surfaces),
        launch_surface=args.launch_surface,
    )
    if args.json:
        print(json.dumps({"ok": True, "steps": [step.__dict__ for step in steps]}, indent=2))
    else:
        for step in steps:
            print(format_step(step))
        print(f"RESULT mcp_tool_surface_probe passed={len(steps)} failed=0")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
