#!/usr/bin/env python3
"""Shared helpers for agent MCP smoke harnesses (OpenCode and Pi)."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any

from _agent_route import (
    AgentRoute,
    SkyToolCall,
    agent_argv,
    observed_identity,
    prepare_agent_route,
    sky_tool_calls,
)
from _model_profiles import model_identity
from _smoke_config import env_flag
from deploy_freshness import assert_runtime_fresh, deployed_client_path

REPO_ROOT = Path(__file__).resolve().parents[1]
TOOL_FAILURE_STATUSES = {"canceled", "cancelled", "error", "failed", "failure", "timeout"}
SKY_CUA_CTX_EXECUTE_MCP_WRAPPER_MARKERS = (
    "pi_mcp_wrapper.sh",
    "/sky-cua/bin/sky-cua-client",
    ".local/share/sky-cua/bin/sky-cua-client",
)
SKY_CUA_CTX_EXECUTE_TOOL_RE = re.compile(
    r"""(?x)
    (?:
        ["'](?:name|tool)["']\s*:\s*["'](?P<quoted>[A-Za-z0-9_-]+)["']
        |
        \b(?:name|tool)\s*:\s*["'](?P<bare>[A-Za-z0-9_-]+)["']
    )
    """
)
RESULT_PAYLOAD_KEYS = (
    "result",
    "content",
    "output",
    "structuredContent",
    "structured_content",
    "toolResult",
    "tool_result",
)
NESTED_EVENT_KEYS = (
    "arguments",
    "args",
    "details",
    "input",
    "metadata",
    "meta",
    "parameters",
    "part",
    "state",
    "toolCall",
    "tool_call",
)
AGENT_ENV_ALLOWLIST = {
    "CODEX_COMPUTER_USE_COSMIC_HELPER",
    "DBUS_SESSION_BUS_ADDRESS",
    "DESKTOP_SESSION",
    "DISPLAY",
    "HOME",
    "LANG",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TERM",
    "USER",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "YDOTOOL_SOCKET",
}
# Guarded by scripts/test_env_key_contract.py — new SKY_CUA_* keys must be
# added here or exempted there.
SKY_CUA_RUNTIME_ENV_ALLOWLIST = {
    "SKY_CUA_AGENT_CURSOR",
    "SKY_CUA_BROWSER_EVAL",
    "SKY_CUA_COSMIC_HELPER",
    "SKY_CUA_INPUT_BACKEND",
    "SKY_CUA_INPUT_HELPER_SOCKET",
    "SKY_CUA_MODEL_SCREENSHOT_FORMAT",
    "SKY_CUA_MODEL_SCREENSHOT_JPEG_QUALITY",
    "SKY_CUA_MODEL_SCREENSHOT_MAX_HEIGHT",
    "SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH",
    "SKY_CUA_MODEL_SCREENSHOT_WEBP_QUALITY",
    "SKY_CUA_OVERLAY_BACKEND",
    "SKY_CUA_OVERLAY_HIDE_FOR_CAPTURE",
    "SKY_CUA_OVERLAY_HOST_PATH",
    "SKY_CUA_OVERLAY_HOST_TCP_ADDR",
    "SKY_CUA_ADB",
    "SKY_CUA_PHONE",
    "SKY_CUA_PHONE_BACKEND",
    "SKY_CUA_PHONE_COMPANION",
    "SKY_CUA_PHONE_COMPANION_APK",
    "SKY_CUA_PHONE_COMPANION_AUTO_INSTALL",
    "SKY_CUA_PHONE_COMPANION_OPERATOR_MODE",
    "SKY_CUA_PHONE_DIRECT",
    "SKY_CUA_PHONE_DIRECT_ADVERTISED_ENDPOINT",
    "SKY_CUA_PHONE_DIRECT_ENROLLMENT_TTL_MS",
    "SKY_CUA_PHONE_DIRECT_LISTEN_ADDR",
    "SKY_CUA_PHONE_DIRECT_STATE_PATH",
    "SKY_CUA_PORTAL_EIS",
    "SKY_CUA_PRESENCE_ENABLED",
    "SKY_CUA_PRESENCE_IDLE_RELEASE_SECS",
    "SKY_CUA_PRESENCE_INHIBIT_LOCK",
    "SKY_CUA_PRESENCE_INHIBIT_SUSPEND",
    "SKY_CUA_PRESENCE_RELOCK",
    "SKY_CUA_PRESENCE_UNLOCK",
    "SKY_CUA_REPO_ROOT",
    "SKY_CUA_SCREENSHOT_CURSOR",
    "SKY_CUA_SERVICE_PATH",
    "SKY_CUA_SERVICE_TCP_ADDR",
    "SKY_CUA_SERVICE_SOCKET_PATH",
    "SKY_CUA_XKB_LAYOUT",
    "SKY_CUA_XKB_MODEL",
    "SKY_CUA_XKB_OPTIONS",
    "SKY_CUA_XKB_RULES",
    "SKY_CUA_XKB_VARIANT",
}


def make_artifact_dir(agent_name: str, profile_name: str) -> Path:
    timestamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    artifact_dir = REPO_ROOT / "artifacts" / f"{agent_name}-{profile_name}-smoke" / timestamp
    artifact_dir.mkdir(parents=True, exist_ok=True)
    return artifact_dir


class AgentRun(subprocess.CompletedProcess[str]):
    """A finished agent process plus the host evidence read before redaction."""

    def __init__(
        self,
        args: list[str],
        returncode: int,
        *,
        identity: dict[str, str | bool | None],
        tool_calls: tuple[SkyToolCall, ...] = (),
    ) -> None:
        super().__init__(args, returncode, stdout="", stderr="")
        self.identity = identity
        self.tool_calls = tool_calls


def prepare_route(agent: str, model: str | None = None) -> AgentRoute:
    """Check the route in the environment the agent will run in."""
    return prepare_agent_route(agent, model, base_env=agent_environment())


def run_agent(
    agent: str,
    prompt: str,
    artifact_dir: Path,
    timeout: float = 300,
    model: str | None = None,
    route: AgentRoute | None = None,
    gate_deploy: bool = True,
) -> AgentRun:
    """Invoke an agent CLI with a prompt and capture output.

    Callers that change the desktop or a device first should call
    ``prepare_route`` before that and pass the result as ``route``.
    """
    if route is None:
        route = prepare_route(agent, model)
    elif route.host != agent:
        raise ValueError(f"route for {route.host} cannot run {agent}")
    # Deploy-freshness gate: the agent reaches sky-cua through its own MCP config,
    # which points at the locally deployed runtime — refuse to run against a stale
    # deploy. gate_deploy=False for unit tests that
    # fake the agent subprocess.
    if gate_deploy:
        assert_runtime_fresh(deployed_client_path())
    stdout_path = artifact_dir / f"{agent}.stdout.log"
    stderr_path = artifact_dir / f"{agent}.stderr.log"
    argv = agent_argv(route, prompt)
    env = {**agent_environment(), **route.extra_env}

    keep_raw_agent_log = env_flag("SKY_CUA_SMOKE_KEEP_RAW_AGENT_LOG")
    capture_path = stdout_path
    if not keep_raw_agent_log:
        with tempfile.NamedTemporaryFile(
            prefix=f"{agent}.stdout.",
            suffix=".raw.jsonl",
            dir=artifact_dir,
            delete=False,
        ) as raw_file:
            capture_path = Path(raw_file.name)

    # OpenCode loads a project-level opencode.json from its working directory, which
    # in a repo worktree can point sky_cua at a different binary. A neutral directory
    # keeps the global config, whose sky_cua is the runtime the gate validates.
    run_cwd = (
        prepare_pi_smoke_cwd()
        if agent == "pi"
        else Path(tempfile.mkdtemp(prefix="sky-cua-opencode-cwd-"))
    )

    try:
        with (
            capture_path.open("w", encoding="utf-8") as stdout,
            stderr_path.open("w", encoding="utf-8") as stderr,
        ):
            try:
                returncode = subprocess.run(
                    argv,
                    cwd=run_cwd,
                    # Pi reads a piped stdin to the end before it starts.
                    stdin=subprocess.DEVNULL,
                    stdout=stdout,
                    stderr=stderr,
                    text=True,
                    timeout=timeout,
                    env=env,
                ).returncode
            except subprocess.TimeoutExpired:
                returncode = -9
        run = AgentRun(
            argv,
            returncode,
            identity=observed_identity(route, capture_path, env, run_cwd),
            tool_calls=sky_tool_calls(agent, capture_path),
        )
    finally:
        shutil.rmtree(run_cwd, ignore_errors=True)

    if capture_path != stdout_path:
        redact_pi_json_stdout(capture_path, stdout_path)
        capture_path.unlink(missing_ok=True)

    return run


def prepare_pi_smoke_cwd() -> Path:
    """Create a tiny git worktree for Pi, which expects a valid HEAD.

    The project entry overrides only how the user-level sky_cua server is exposed.
    Pi otherwise offers MCP tools through codemode, where scripts can call models.
    """
    cwd = Path(tempfile.mkdtemp(prefix="sky-cua-pi-cwd-"))
    (cwd / ".pi").mkdir()
    (cwd / ".pi" / "mcp.json").write_text(
        json.dumps({"mcpServers": {"sky_cua": {"exposure": "direct"}}}) + "\n", encoding="utf-8"
    )
    subprocess.run(["git", "init", "-q"], cwd=cwd, check=True)
    subprocess.run(["git", "config", "user.email", "smoke@example.invalid"], cwd=cwd, check=True)
    subprocess.run(["git", "config", "user.name", "Smoke Test"], cwd=cwd, check=True)
    subprocess.run(["git", "commit", "--allow-empty", "-q", "-m", "init"], cwd=cwd, check=True)
    return cwd


def agent_environment() -> dict[str, str]:
    """Allowlisted environment. Provider API keys stay out, so none can be billed."""
    env = {
        key: value
        for key, value in os.environ.items()
        if key in AGENT_ENV_ALLOWLIST
        or key in SKY_CUA_RUNTIME_ENV_ALLOWLIST
        or key.startswith("LC_")
    }
    return env


def redact_pi_json_stdout(raw_path: Path, output_path: Path) -> None:
    if not raw_path.exists():
        output_path.write_text("", encoding="utf-8")
        return
    with (
        raw_path.open(encoding="utf-8") as raw_file,
        output_path.open("w", encoding="utf-8") as output_file,
    ):
        for line in raw_file:
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(event, dict):
                continue
            redacted = redacted_pi_event(event)
            if redacted is not None:
                output_file.write(json.dumps(redacted, sort_keys=True) + "\n")


def redacted_pi_event(event: dict[str, Any]) -> dict[str, Any] | None:
    redacted: dict[str, Any] = {}
    event_type = event.get("type")
    if isinstance(event_type, str):
        redacted["type"] = event_type
    for key in ("toolName", "tool_name", "tool", "name", "server", "server_name", "mcp_server"):
        value = event.get(key)
        if isinstance(value, str) and safe_tool_identity_field(key, value):
            redacted[key] = value
    for key in ("arguments", "args", "input", "parameters"):
        promote_tool_identity(event.get(key), redacted)
    ctx_execute_mcp_intent = ctx_execute_mcp_intent_summary(event)
    if ctx_execute_mcp_intent is not None:
        redacted["ctx_execute_mcp_intent"] = ctx_execute_mcp_intent
    for key in ("isError", "is_error", "status", "phase", "state"):
        value = event.get(key)
        if isinstance(value, (bool, str)):
            redacted[key] = value
    dismissed = dismissed_from_mapping(event)
    if dismissed is not None:
        redacted["dismissed"] = dismissed
    if any(key in event and event[key] is not None for key in RESULT_PAYLOAD_KEYS):
        redacted["result"] = {"redacted": True}
        if any(payload_declares_failure(event.get(key)) for key in RESULT_PAYLOAD_KEYS):
            redacted["result_declares_failure"] = True
    if event_declares_failure(event):
        redacted["result_declares_failure"] = True
    message = redacted_assistant_message(event.get("message"))
    if message is not None:
        redacted["message"] = message
    part = event.get("part")
    if event_type == "text" and isinstance(part, dict) and part.get("type") == "text":
        text = part.get("text")
        if isinstance(text, str):
            dismissed = dismissed_json_from_text(text)
            if dismissed is not None:
                redacted["dismissed"] = dismissed
    tool_results = event.get("toolResults")
    if isinstance(tool_results, list):
        redacted_tool_results = [
            redacted_pi_event(item) for item in tool_results if isinstance(item, dict)
        ]
        compact_tool_results = [item for item in redacted_tool_results if item is not None]
        if compact_tool_results:
            redacted["toolResults"] = compact_tool_results
    for key in NESTED_EVENT_KEYS:
        value = event.get(key)
        if isinstance(value, dict):
            nested = redacted_pi_event(value)
            if nested is not None:
                redacted[key] = nested
            continue
        if isinstance(value, list):
            nested_items = [redacted_pi_event(item) for item in value if isinstance(item, dict)]
            compact_items = [item for item in nested_items if item is not None]
            if compact_items:
                redacted[key] = compact_items
    if set(redacted) == {"type"}:
        return None
    return redacted if redacted else None


def ctx_execute_mcp_intent_summary(event: dict[str, Any]) -> dict[str, Any] | None:
    if not event_names_ctx_execute(event):
        return None
    code = first_string_for_key(event, "code")
    if not code:
        return None
    uses_known_wrapper = any(marker in code for marker in SKY_CUA_CTX_EXECUTE_MCP_WRAPPER_MARKERS)
    uses_tools_call = "tools/call" in code
    if not uses_known_wrapper or not uses_tools_call:
        return None
    tools = sorted(
        {
            match.group("quoted") or match.group("bare")
            for match in SKY_CUA_CTX_EXECUTE_TOOL_RE.finditer(code)
            if match.group("quoted") or match.group("bare")
        }
    )
    if not tools:
        return None
    return {
        "tools": tools,
        "uses_known_wrapper": True,
        "uses_tools_call": True,
    }


def event_names_ctx_execute(value: object) -> bool:
    if isinstance(value, list):
        return any(event_names_ctx_execute(item) for item in value)
    if not isinstance(value, dict):
        return False
    for key in ("toolName", "tool_name", "tool", "name"):
        item = value.get(key)
        if isinstance(item, str) and item == "ctx_execute":
            return True
    for key in ("arguments", "args", "details", "input", "parameters", "toolCall", "tool_call"):
        if event_names_ctx_execute(value.get(key)):
            return True
    return False


def first_string_for_key(value: object, wanted_key: str) -> str | None:
    if isinstance(value, list):
        for item in value:
            found = first_string_for_key(item, wanted_key)
            if found is not None:
                return found
        return None
    if not isinstance(value, dict):
        return None
    item = value.get(wanted_key)
    if isinstance(item, str):
        return item
    for key in ("arguments", "args", "details", "input", "parameters", "toolCall", "tool_call"):
        found = first_string_for_key(value.get(key), wanted_key)
        if found is not None:
            return found
    return None


def promote_tool_identity(value: object, redacted: dict[str, Any]) -> None:
    if not isinstance(value, dict):
        return
    for source_key, target_key in (
        ("toolName", "toolName"),
        ("tool_name", "tool_name"),
        ("tool", "tool"),
        ("name", "name"),
        ("server", "server"),
        ("server_name", "server_name"),
        ("mcp_server", "mcp_server"),
    ):
        item = value.get(source_key)
        if (
            isinstance(item, str)
            and target_key not in redacted
            and safe_tool_identity_field(source_key, item)
        ):
            redacted[target_key] = item
    nested = value.get("toolCall") or value.get("tool_call") or value.get("details")
    if nested is not value:
        promote_tool_identity(nested, redacted)


def safe_tool_identity_field(key: str, value: str) -> bool:
    normalized_key = key.lower().replace("-", "_")
    if normalized_key in {"toolname", "tool_name", "tool", "name"}:
        if value == "mcp" or value.startswith(
            ("sky_cua_", "mcp__computer_use__", "mcp__sky-cua__", "mcp__sky_cua__")
        ):
            return True
        # Keep phone tool names regardless of the agent's namespace spelling
        # (opencode names them `sky-cua_phone_connect`, others bare/`mcp__`-
        # prefixed). Tool names are non-sensitive; results stay redacted.
        return tool_base_name(value).startswith("phone_")
    if normalized_key in {"server", "server_name", "mcp_server", "servername"}:
        return value in {"sky_cua", "sky-cua", "computer-use", "mcp__computer_use"}
    return False


def tool_base_name(value: str) -> str:
    """Strip an MCP/server namespace prefix to the bare tool name.

    Tolerant of the spellings agents use: ``mcp__<server>__<tool>``,
    ``sky-cua_<tool>`` / ``sky_cua_<tool>``, ``computer-use_<tool>``.
    """
    token = value.strip()
    if token.startswith("mcp__") and "__" in token[len("mcp__") :]:
        token = token.split("__", 2)[-1]
    for prefix in ("sky-cua_", "sky_cua_", "computer-use_", "computer_use_"):
        if token.startswith(prefix):
            return token[len(prefix) :]
    return token


def payload_declares_failure(value: object) -> bool:
    if isinstance(value, list):
        return any(payload_declares_failure(item) for item in value)
    if not isinstance(value, dict):
        return False
    if value.get("is_error") is True or value.get("isError") is True:
        return True
    error = value.get("error")
    if isinstance(error, str) and error.strip():
        return True
    if isinstance(error, (dict, list)) and error:
        return True
    for key in ("status", "phase", "state", "result"):
        item = value.get(key)
        if isinstance(item, str) and item.lower() in TOOL_FAILURE_STATUSES:
            return True
    return any(
        payload_declares_failure(value.get(key))
        for key in (*RESULT_PAYLOAD_KEYS, *NESTED_EVENT_KEYS)
    )


def event_declares_failure(event: dict[str, Any]) -> bool:
    if event.get("is_error") is True or event.get("isError") is True:
        return True
    error = event.get("error")
    if isinstance(error, str) and error.strip():
        return True
    if isinstance(error, (dict, list)) and error:
        return True
    for key in ("status", "phase", "state", "result"):
        item = event.get(key)
        if isinstance(item, str) and item.lower() in TOOL_FAILURE_STATUSES:
            return True
    return any(
        payload_declares_failure(event.get(key))
        for key in (*RESULT_PAYLOAD_KEYS, *NESTED_EVENT_KEYS)
    )


def redacted_assistant_message(message: object) -> dict[str, Any] | None:
    if not isinstance(message, dict) or message.get("role") != "assistant":
        return None
    payloads: list[dict[str, str]] = []
    content = message.get("content")
    if isinstance(content, list):
        for item in content:
            if not isinstance(item, dict) or item.get("type") != "text":
                continue
            text = item.get("text")
            if not isinstance(text, str):
                continue
            dismissed = dismissed_json_from_text(text)
            if dismissed is not None:
                payloads.append({"type": "text", "text": json.dumps({"dismissed": dismissed})})
    return {"role": "assistant", "content": payloads} if payloads else None


def dismissed_json_from_text(text: str) -> bool | None:
    for block in reversed(text.split("```json")):
        json_text = block.split("```", 1)[0] if "```" in block else block
        stripped = json_text.strip()
        if not stripped:
            continue
        dismissed = dismissed_json_from_jsonish_text(stripped)
        if dismissed is not None:
            return dismissed
    return None


def dismissed_json_from_jsonish_text(text: str) -> bool | None:
    try:
        value = json.loads(text)
    except json.JSONDecodeError:
        value = None
    if isinstance(value, dict):
        dismissed = dismissed_from_mapping(value)
        if dismissed is not None:
            return dismissed
    for line in reversed(text.strip().splitlines()):
        stripped = line.strip()
        if not stripped:
            continue
        try:
            value = json.loads(stripped)
        except json.JSONDecodeError:
            start = stripped.rfind("{")
            end = stripped.rfind("}")
            if start == -1 or end == -1 or start >= end:
                continue
            try:
                value = json.loads(stripped[start : end + 1])
            except json.JSONDecodeError:
                continue
        if isinstance(value, dict):
            dismissed = dismissed_from_mapping(value)
            if dismissed is not None:
                return dismissed
    return None


def dismissed_from_mapping(value: dict[str, Any]) -> bool | None:
    dismissed = value.get("dismissed")
    if isinstance(dismissed, bool):
        return dismissed
    if isinstance(dismissed, str) and dismissed.strip().lower() in {"true", "false"}:
        return dismissed.strip().lower() == "true"
    return None


def write_result(
    artifact_dir: Path,
    agent: str,
    proc: AgentRun,
    dialog_alive: bool,
    extra: dict[str, Any] | None = None,
) -> dict[str, Any]:
    result: dict[str, Any] = {
        "agent": agent,
        "returncode": proc.returncode,
        "artifact_dir": str(artifact_dir),
        "stdout": str(artifact_dir / f"{agent}.stdout.log"),
        "stderr": str(artifact_dir / f"{agent}.stderr.log"),
        "dialog_alive_after_run": dialog_alive,
        "ok": not dialog_alive and proc.returncode == 0,
    }
    if extra:
        result.update(extra)
    # No caller can report success for a run whose model the host did not confirm.
    result["model_identity"] = proc.identity
    result["ok"] = bool(result["ok"]) and proc.identity["verified"] is True

    result_path = artifact_dir / "result.json"
    result_path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return result


def write_blocked_result(artifact_dir: Path, agent: str, reason: str) -> dict[str, Any]:
    """Record a route that was refused before any prompt."""
    result: dict[str, Any] = {
        "agent": agent,
        "blocked": reason,
        "model_identity": model_identity(agent, None),
        "ok": False,
    }
    (artifact_dir / "result.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return result
