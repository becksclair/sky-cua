"""Unit tests for the grouped MCP tool-surface probe helpers."""

from __future__ import annotations

import copy
from pathlib import Path
from typing import Any

import pytest

import probe_mcp_tool_surface as probe


def test_tool_names_extracts_only_string_names() -> None:
    names = probe.tool_names(
        [
            {"name": "status"},
            {"name": "phone_connection"},
            {"name": 3},
            {"description": "missing"},
        ]
    )

    assert names == {"status", "phone_connection"}


def test_resolve_installed_client_uses_codex_plugin_cache(tmp_path: Path) -> None:
    client = (
        tmp_path / "plugins" / "cache" / "local" / "sky-cua" / "local" / "bin" / "sky-cua-client"
    )
    client.parent.mkdir(parents=True)
    client.write_text("#!/bin/sh\n", encoding="utf-8")

    assert probe.resolve_client(installed=True, codex_home=tmp_path) == client


def test_require_exact_grouped_tools_report_contract_violations() -> None:
    probe.require_exact_grouped_tools(set(probe.GROUPED_TOOLS))
    for unavailable in ("browser_eval", "browser_rank", "browser_move_mouse"):
        with pytest.raises(probe.ProbeFailure, match=unavailable):
            probe.require_exact_grouped_tools(set(probe.GROUPED_TOOLS) | {unavailable})

    for name in ("phone_connection", "phone_node_action", "phone_global_action", "phone_key_event"):
        with pytest.raises(probe.ProbeFailure, match=rf"missing=.*{name}"):
            probe.require_exact_grouped_tools(set(probe.GROUPED_TOOLS) - {name})

    with pytest.raises(probe.ProbeFailure, match=r"extra=.*unexpected_tool"):
        probe.require_exact_grouped_tools(set(probe.GROUPED_TOOLS) | {"unexpected_tool"})


def test_macos_launch_surface_expected_tools() -> None:
    without_launch = set(probe.GROUPED_TOOLS) - {"desktop_launch_app"}
    probe.require_exact_grouped_tools(without_launch, probe.SURFACE_NAMES, "macos-off")
    with pytest.raises(probe.ProbeFailure, match=r"extra=.*desktop_launch_app"):
        probe.require_exact_grouped_tools(
            set(probe.GROUPED_TOOLS), probe.SURFACE_NAMES, "macos-off"
        )
    for surface in ("macos-on", "linux-isolated"):
        probe.require_exact_grouped_tools(set(probe.GROUPED_TOOLS), probe.SURFACE_NAMES, surface)
        with pytest.raises(probe.ProbeFailure, match=r"missing=.*desktop_launch_app"):
            probe.require_exact_grouped_tools(without_launch, probe.SURFACE_NAMES, surface)


def test_default_launch_surface_follows_the_host(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(probe.sys, "platform", "darwin")
    assert probe.default_launch_surface() == "macos-off"
    monkeypatch.setattr(probe.sys, "platform", "linux")
    assert probe.default_launch_surface() == "linux-isolated"


def test_make_client_pins_the_macos_launch_policy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    captured: list[dict[str, str]] = []

    class FakeClient:
        def __init__(self, _command: list[str], *, base_env: dict[str, str], client_name: str):
            captured.append(base_env)

    monkeypatch.setattr(probe, "McpClient", FakeClient)
    monkeypatch.setattr(probe, "resolve_client", lambda _installed, _home: tmp_path / "client")
    monkeypatch.setenv("SKY_CUA_MACOS_APP_LAUNCH", "1")
    common: dict[str, Any] = {
        "installed": False,
        "phone_enabled": False,
        "codex_home": tmp_path,
        "surfaces": probe.SURFACE_NAMES,
    }

    probe.make_client(**common, launch_surface="macos-off")
    assert captured[-1]["SKY_CUA_MACOS_APP_LAUNCH"] == "0"

    probe.make_client(**common, launch_surface="macos-on", config_dir=tmp_path)
    assert "SKY_CUA_MACOS_APP_LAUNCH" not in captured[-1]
    config = Path(captured[-1]["SKY_CUA_CONFIG_PATH"])
    assert config.read_text(encoding="utf-8") == "macos_app_launch = true\n"
    assert captured[-1]["SKY_CUA_SERVICE_SOCKET_PATH"] == str(tmp_path / "run/service.sock")
    assert captured[-1]["XDG_RUNTIME_DIR"] == str(tmp_path / "run")
    with pytest.raises(ValueError, match="config directory"):
        probe.make_client(**common, launch_surface="macos-on")


def test_disabled_tool_payload_requires_the_opt_in_code() -> None:
    result = {
        "isError": True,
        "structuredContent": {"code": "MacosAppLaunchDisabled", "message": "off"},
    }
    probe.disabled_tool_payload(result, tool="desktop_launch_app", code="MacosAppLaunchDisabled")
    with pytest.raises(probe.ProbeFailure, match="wrong error"):
        probe.disabled_tool_payload(result, tool="desktop_launch_app", code="InvalidRequest")
    with pytest.raises(probe.ProbeFailure, match="isError"):
        probe.disabled_tool_payload(
            {**result, "isError": False}, tool="desktop_launch_app", code="MacosAppLaunchDisabled"
        )


def test_surface_subset_expected_tools_and_parser() -> None:
    browser_only = set(probe.SHARED_TOOLS) | set(probe.BROWSER_TOOLS) | {"capture_screen"}
    probe.require_exact_grouped_tools(browser_only, frozenset({"browser"}))
    assert probe.parse_surfaces("desktop,phone") == frozenset({"desktop", "phone"})
    with pytest.raises(ValueError, match="desktop,browser,phone"):
        probe.parse_surfaces("browser,telepathy")


def test_grouped_payload_requires_identity_and_result() -> None:
    payload = probe.grouped_payload(
        {
            "structuredContent": {
                "tool": "status",
                "branch": "phone",
                "result": {"structuredContent": {"adb_available": False}},
            }
        },
        tool="status",
        branch="phone",
    )

    assert payload["tool"] == "status"

    with pytest.raises(probe.ProbeFailure, match="wrong branch"):
        probe.grouped_payload(
            {
                "structuredContent": {
                    "tool": "status",
                    "branch": "browser",
                    "result": {},
                }
            },
            tool="status",
            branch="phone",
        )


def test_grouped_error_payload_requires_structured_error_code() -> None:
    payload = probe.grouped_error_payload(
        {
            "isError": True,
            "structuredContent": {
                "tool": "status",
                "branch": None,
                "error": {"code": "InvalidRequest", "message": "bad branch"},
            },
        },
        tool="status",
        code="InvalidRequest",
    )

    assert payload["error"]["code"] == "InvalidRequest"

    delegated_payload = probe.grouped_error_payload(
        {
            "isError": True,
            "structuredContent": {
                "tool": "desktop_launch_app",
                "branch": "default",
                "result": {"code": "IsolatedDesktopRequired", "message": "disabled"},
            },
        },
        tool="desktop_launch_app",
        code="IsolatedDesktopRequired",
        branch="default",
    )

    assert delegated_payload["result"]["code"] == "IsolatedDesktopRequired"

    with pytest.raises(probe.ProbeFailure, match="wrong error code"):
        probe.grouped_error_payload(
            {
                "isError": True,
                "structuredContent": {
                    "tool": "status",
                    "branch": None,
                    "result": {"code": "InvalidRequest", "message": "wrong slot"},
                },
            },
            tool="status",
            code="InvalidRequest",
        )

    with pytest.raises(probe.ProbeFailure, match="wrong error code"):
        probe.grouped_error_payload(
            {
                "isError": True,
                "structuredContent": {
                    "tool": "status",
                    "error": {"code": "Other"},
                },
            },
            tool="status",
            code="InvalidRequest",
        )


def test_require_grouped_action_shape_rejects_vague_action_tools() -> None:
    base_tools: list[dict[str, Any]] = [
        {
            "name": "doctor",
            "annotations": {"readOnlyHint": True},
            "inputSchema": {"type": "object"},
        },
        {
            "name": "status",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "component": {"type": "string"},
                    "refresh_devices": {"type": "boolean"},
                    "session_id": {"type": "string"},
                },
            },
        },
        {
            "name": "browser_input",
            "inputSchema": {
                "properties": {
                    "operation": {"enum": ["click", "type_text", "press_key"]},
                    "tab_id": {"type": "string"},
                    "text": {"type": "string"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                }
            },
        },
        {
            "name": "browser_scroll",
            "inputSchema": {
                "properties": {
                    "tab_id": {"type": "string"},
                    "delta_y": {"type": "number"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                }
            },
        },
        {
            "name": "browser_open",
            "inputSchema": {"properties": {"url": {"pattern": r"^(https?://[^\s]+|about:blank)$"}}},
        },
        {
            "name": "desktop_pointer",
            "description": "do not call with only operation",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                },
            },
        },
        {
            "name": "desktop_action",
            "description": "do not call with only operation",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string"},
                    "element_index": {"type": "integer"},
                    "action_name": {"type": "string"},
                },
            },
        },
        {
            "name": "desktop_keyboard",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string"},
                    "key": {"type": "string"},
                    "text": {"type": "string"},
                },
            },
        },
        {
            "name": "desktop_launch_app",
            "description": "Launch an application into the agent's private isolated desktop.",
            "inputSchema": {
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": {
                        "type": "string",
                        "minLength": 1,
                    },
                    "args": {
                        "type": "array",
                        "items": {
                            "type": "string",
                            "minLength": 1,
                        },
                    },
                },
            },
        },
        {
            "name": "phone_pointer",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string"},
                    "session_id": {"type": "string"},
                    "x": {"type": "number"},
                    "y": {"type": "number"},
                    "start_x": {"type": "number"},
                    "start_y": {"type": "number"},
                    "end_x": {"type": "number"},
                    "end_y": {"type": "number"},
                    "phone_snapshot_id": {"type": "string"},
                },
            },
        },
        {
            "name": "observe",
            "inputSchema": {"properties": {"backend": {"enum": ["auto", "adb", "companion"]}}},
        },
        {
            "name": "capture_screen",
            "inputSchema": {"properties": {"backend": {"enum": ["auto", "adb", "companion"]}}},
        },
        {
            "name": "phone_connection",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string"},
                    "session_id": {"type": "string"},
                    "backend": {"enum": ["auto", "adb", "companion", "scrcpy"]},
                },
            },
        },
        {
            "name": "capture_desktop",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window_id": {"type": "string"},
                    "display_id": {
                        "anyOf": [
                            {"type": "string", "minLength": 1},
                            {"type": "string", "const": ""},
                            {"type": "null"},
                        ]
                    },
                    "display_name": {
                        "anyOf": [
                            {"type": "string", "minLength": 1},
                            {"type": "string", "const": ""},
                            {"type": "null"},
                        ]
                    },
                },
            },
        },
        {
            "name": "desktop_scroll",
            "inputSchema": {"properties": {"pages": {"minimum": 1}}},
        },
        {
            "name": "phone_app_install",
            "inputSchema": {
                "required": ["appshot_id"],
                "properties": {
                    "session_id": {"type": "string"},
                    "apk_paths": {"minItems": 1},
                    "appshot_id": {"type": "string"},
                },
            },
        },
        {
            "name": "phone_app_action",
            "inputSchema": {"properties": {"package_name": {"type": "string"}}},
        },
        {
            "name": "phone_setup",
            "annotations": {"destructiveHint": True, "idempotentHint": True},
            "inputSchema": {"type": "object"},
        },
        {
            "name": "phone_app_force_stop",
            "annotations": {"destructiveHint": True, "idempotentHint": True},
            "inputSchema": {"type": "object"},
        },
    ]

    probe.require_grouped_action_shape(base_tools)

    weak_launch_command = copy.deepcopy(base_tools)
    launch_index = next(
        index
        for index, tool in enumerate(weak_launch_command)
        if tool["name"] == "desktop_launch_app"
    )
    weak_launch_command[launch_index]["inputSchema"]["properties"]["command"] = {
        "anyOf": [
            {"type": "string", "minLength": 1},
            {"type": "string", "const": ""},
            {"type": "null"},
        ]
    }
    with pytest.raises(probe.ProbeFailure, match="desktop_launch_app command"):
        probe.require_grouped_action_shape(weak_launch_command)

    weak_launch_args = copy.deepcopy(base_tools)
    weak_launch_args[launch_index]["inputSchema"]["properties"]["args"]["items"] = {
        "anyOf": [
            {"type": "string", "minLength": 1},
            {"type": "string", "const": ""},
            {"type": "null"},
        ]
    }
    with pytest.raises(probe.ProbeFailure, match="desktop_launch_app args items"):
        probe.require_grouped_action_shape(weak_launch_args)

    # macOS opted in: only a bundle_id selector, never the Linux command line.
    with pytest.raises(probe.ProbeFailure, match="only bundle_id"):
        probe.require_grouped_action_shape(base_tools, "macos-on")
    macos_tools = copy.deepcopy(base_tools)
    macos_tools[launch_index] = {
        "name": "desktop_launch_app",
        "description": "Open one installed macOS app by bundle_id.",
        "inputSchema": {
            "type": "object",
            "required": ["bundle_id"],
            "additionalProperties": False,
            "properties": {"bundle_id": {"type": "string", "pattern": "^x$"}},
        },
    }
    probe.require_grouped_action_shape(macos_tools, "macos-on")
    with pytest.raises(probe.ProbeFailure, match="isolated-desktop scope"):
        probe.require_grouped_action_shape(macos_tools)
    loose_macos = copy.deepcopy(macos_tools)
    del loose_macos[launch_index]["inputSchema"]["additionalProperties"]
    with pytest.raises(probe.ProbeFailure, match="unknown fields"):
        probe.require_grouped_action_shape(loose_macos, "macos-on")
    # Withdrawn on macOS: the launch shape is not inspected at all.
    probe.require_grouped_action_shape(
        [tool for tool in base_tools if tool["name"] != "desktop_launch_app"], "macos-off"
    )

    vague_pointer = [dict(tool) for tool in base_tools]
    pointer_index = next(
        index for index, tool in enumerate(vague_pointer) if tool["name"] == "desktop_pointer"
    )
    vague_pointer[pointer_index] = {
        "name": "desktop_pointer",
        "description": "do not call with only operation",
        "inputSchema": {"type": "object", "properties": {"operation": {"type": "string"}}},
    }
    with pytest.raises(probe.ProbeFailure, match="desktop_pointer"):
        probe.require_grouped_action_shape(vague_pointer)


def test_require_no_top_level_composition_rejects_advertised_composition() -> None:
    probe.require_no_top_level_composition(
        [
            {"name": "status", "inputSchema": {"type": "object", "properties": {}}},
            {"name": "doctor", "inputSchema": {"type": "object"}},
        ]
    )

    with pytest.raises(probe.ProbeFailure, match=r"desktop_pointer.*allOf"):
        probe.require_no_top_level_composition(
            [
                {
                    "name": "desktop_pointer",
                    "inputSchema": {
                        "type": "object",
                        "allOf": [{"required": ["x", "y"]}],
                    },
                }
            ]
        )
