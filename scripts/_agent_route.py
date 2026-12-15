"""Model route checks and host evidence for agent smokes.

Every check here runs without inference. A route is approved only when the host
CLI lists the exact approved model, holds a stored account login for it, and has
no configuration that could send the request elsewhere. After a run, the model
identity and the sky-cua tool calls come from records the host itself wrote.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from _model_profiles import ModelPolicyError, model_identity, resolve_model

HOST_QUERY_TIMEOUT_S = 60.0
PI_TOOL_PREFIX = "mcp__sky_cua__"
OPENCODE_SERVER = "sky_cua"
OPENCODE_BUILTIN_AGENTS = ("build", "plan", "general", "explore", "compaction", "summary")


@dataclass(frozen=True)
class AgentRoute:
    """A host whose approved model route passed every check that needs no inference."""

    host: str
    model: str

    @property
    def extra_env(self) -> dict[str, str]:
        if self.host == "opencode":
            return {"OPENCODE_CONFIG_CONTENT": json.dumps(opencode_run_config(self.model))}
        return {}


@dataclass(frozen=True)
class SkyToolCall:
    """One sky-cua MCP call the host recorded, without its payload."""

    tool: str
    operation: str | None
    succeeded: bool


def _blocked(host: str, reason: str) -> ModelPolicyError:
    return ModelPolicyError(f"blocked: {host}: {reason}")


def opencode_run_config(model: str) -> dict[str, object]:
    """Per-run OpenCode config that leaves one model and only the sky-cua tools.

    ``--model`` covers the main agent only. OpenCode picks its own small model for
    session titles, and user agents and plugins can name others.
    """
    permissions = [
        {"action": "*", "resource": "*", "effect": "deny"},
        *(
            {"action": action, "resource": "*", "effect": "allow"}
            for action in ("skill", f"{OPENCODE_SERVER}_*")
        ),
    ]
    provider = model.split("/", 1)[0]
    return {
        "model": model,
        "small_model": model,
        "default_agent": "build",
        # A code-mode script chooses its own output. Require the host's
        # direct MCP tool records, including the returned result.
        "mcp": {"servers": {OPENCODE_SERVER: {"codemode": False}}},
        "permissions": permissions,
        "policies": [
            {"action": "plugin.use", "resource": "*", "effect": "deny"},
            {"action": "provider.use", "resource": "*", "effect": "deny"},
            {"action": "provider.use", "resource": provider, "effect": "allow"},
        ],
        "agents": {
            "title": {"disabled": True},
            **{
                name: {"model": model, "permissions": permissions}
                for name in OPENCODE_BUILTIN_AGENTS
            },
        },
    }


def agent_argv(route: AgentRoute, prompt: str) -> list[str]:
    if route.host == "opencode":
        return [
            *("opencode", "run", "--standalone", "--auto", "--format", "json"),
            *("--agent", "build", "--model", route.model, prompt),
        ]
    if route.host == "pi":
        # Extensions and codemode scripts can call other models, so only the
        # built-in MCP client loads and only sky-cua tools are declared.
        return [
            *("pi", "--model", route.model, "--no-session"),
            *("--no-extensions", "--extension", "builtin:mcp", "--approve"),
            *("--tools", f"{PI_TOOL_PREFIX}*", "--mode", "json", "-p", prompt),
        ]
    raise _blocked(route.host, "no approved agent command")


def prepare_agent_route(
    host: str, model: str | None = None, *, base_env: Mapping[str, str]
) -> AgentRoute:
    """Approve one host route without inference, or raise ``ModelPolicyError``."""
    selected = resolve_model(host, model)
    if shutil.which(host) is None:
        raise _blocked(host, "CLI not found on PATH")
    route = AgentRoute(host, selected)
    if host == "opencode":
        check = _check_opencode
    elif host == "pi":
        check = _check_pi
    else:
        raise _blocked(host, "no agent adapter")
    env = {**base_env, **route.extra_env}
    with tempfile.TemporaryDirectory(prefix=f"sky-cua-{host}-route-") as cwd:
        check(route, env, Path(cwd))
    return route


def _query(
    host: str,
    argv: list[str],
    env: Mapping[str, str],
    cwd: Path,
    *,
    ok_codes: tuple[int, ...] = (0,),
) -> str:
    """Run one host query. Its output may hold account details, so never echo it."""
    try:
        proc = subprocess.run(
            argv,
            cwd=cwd,
            env=dict(env),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=HOST_QUERY_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise _blocked(host, f"`{argv[1]}` query failed ({type(exc).__name__})") from None
    if proc.returncode not in ok_codes:
        raise _blocked(host, f"`{argv[1]}` query exited {proc.returncode}")
    return proc.stdout


def _query_json(
    host: str,
    argv: list[str],
    env: Mapping[str, str],
    cwd: Path,
    *,
    ok_codes: tuple[int, ...] = (0,),
) -> Any:
    try:
        return json.loads(_query(host, argv, env, cwd, ok_codes=ok_codes))
    except json.JSONDecodeError:
        raise _blocked(host, f"`{argv[1]}` query returned no JSON") from None


def _check_opencode(route: AgentRoute, env: Mapping[str, str], cwd: Path) -> None:
    host = route.host
    provider = route.model.split("/", 1)[0]
    sources = _query_json(host, ["opencode", "debug", "config", "--standalone"], env, cwd)
    for source in sources if isinstance(sources, list) else [None]:
        info = source.get("info", {}) if isinstance(source, dict) else None
        if not isinstance(info, dict):
            raise _blocked(host, "unreadable configuration")
        if provider in (info.get("providers") or {}):
            raise _blocked(host, f"configuration overrides the {provider} provider")

    listed = _query_json(
        host, ["opencode", "auth", "list", "--standalone", "--format", "json"], env, cwd
    )
    connections = [
        connection
        for entry in (listed if isinstance(listed, list) else [])
        if isinstance(entry, dict) and entry.get("id") == provider
        for connection in entry.get("connections") or []
    ]
    if not connections:
        raise _blocked(host, f"no {provider} account login")
    if any(
        not isinstance(connection, dict) or connection.get("method") != "oauth"
        for connection in connections
    ):
        raise _blocked(host, f"{provider} must use only an account login, not an API key")

    models = _query(host, ["opencode", "models", "--standalone"], env, cwd).splitlines()
    if route.model not in (line.strip() for line in models):
        raise _blocked(host, f"{route.model} is not in the model catalog")


def _check_pi(route: AgentRoute, env: Mapping[str, str], cwd: Path) -> None:
    host = route.host
    provider, model_id = route.model.split("/", 1)
    models_path = Path(env.get("HOME", "~")).expanduser() / ".pi" / "agent" / "models.json"
    if models_path.exists():
        try:
            custom = json.loads(models_path.read_text(encoding="utf-8"))
            overridden = provider in custom.get("providers", {})
        except (OSError, ValueError, AttributeError, TypeError):
            raise _blocked(host, "unreadable models.json") from None
        if overridden:
            raise _blocked(host, f"models.json overrides the {provider} provider")

    auth = _query_json(
        host,
        ["pi", "auth", "check", "--model", route.model, "--json", "--no-refresh"],
        env,
        cwd,
        ok_codes=(0, 1),
    )
    if not isinstance(auth, dict) or auth.get("status") != "ready":
        raise _blocked(host, f"no {provider} account login (openai-codex is a separate provider)")
    if auth.get("provider") != provider or auth.get("authType") != "oauth":
        raise _blocked(host, f"{provider} must use only an account login, not an API key")

    listing = _query(host, ["pi", "--no-extensions", "--list-models", model_id], env, cwd)
    rows = [line.split() for line in listing.splitlines()]
    header = next((row for row in rows if row[:2] == ["provider", "model"]), None)
    row = next((row for row in rows if row[:2] == [provider, model_id]), None)
    if header is None or row is None or len(row) != len(header):
        raise _blocked(host, f"{route.model} is not in the model catalog")
    if dict(zip(header, row, strict=True)).get("images") != "yes":
        raise _blocked(host, f"{route.model} is listed without image input")


def _events(path: Path) -> Iterator[dict[str, Any]]:
    if not path.exists():
        return
    with path.open(encoding="utf-8") as log:
        for line in log:
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(event, dict):
                yield event


def _as_dict(value: object) -> dict[str, Any]:
    return value if isinstance(value, dict) else {}


def observed_identity(
    route: AgentRoute, stdout_path: Path, env: Mapping[str, str], cwd: Path
) -> dict[str, str | bool | None]:
    """Identity from every assistant message the host recorded for this run.

    This is the provider and model the host says it used. It does not prove which
    model the provider served. One mismatched message fails the whole run.
    """
    if route.host == "pi":
        observed = [
            (message.get("provider"), message.get(field))
            for event in _events(stdout_path)
            if event.get("type") == "message_end"
            and (message := _as_dict(event.get("message"))).get("role") == "assistant"
            for field in ("model", "responseModel")
            if field == "model" or message.get(field) is not None
        ]
    else:
        observed = _opencode_session_models(route, stdout_path, env, cwd)
    identity = model_identity(route.host, None)
    for provider, model in observed:
        identity = model_identity(
            route.host,
            model if isinstance(model, str) else None,
            provider=provider if isinstance(provider, str) else "unknown",
        )
        if not identity["verified"]:
            break
    return identity


def _opencode_session_models(
    route: AgentRoute, stdout_path: Path, env: Mapping[str, str], cwd: Path
) -> list[tuple[object, object]]:
    """OpenCode run events omit the model, so read it from the session record."""
    sessions = dict.fromkeys(
        session
        for event in _events(stdout_path)
        if isinstance(session := event.get("sessionID"), str)
    )
    if len(sessions) != 1:
        return []
    session = next(iter(sessions))
    if not session:
        return []
    try:
        record = _query_json(
            route.host,
            ["opencode", "session", "export", "--standalone", session],
            env,
            cwd,
        )
    except ModelPolicyError:
        return []
    messages = _as_dict(record).get("messages")
    observed: list[tuple[object, object]] = []
    for message in messages if isinstance(messages, list) else []:
        info = _as_dict(_as_dict(message).get("info") or message)
        if info.get("type") == "assistant":
            model = _as_dict(info.get("model"))
            observed.append((model.get("providerID"), model.get("id")))
    return observed


TOOL_FAILURE_STATUSES = {"canceled", "cancelled", "error", "failed", "failure", "timeout"}
RESULT_PAYLOAD_KEYS = (
    "result",
    "content",
    "output",
    "structuredContent",
    "structured_content",
    "toolResult",
    "tool_result",
)


def payload_declares_failure(value: object) -> bool:
    """Check result envelopes, including MCP JSON encoded as text."""
    if isinstance(value, str) and value.lstrip().startswith(("{", "[")):
        try:
            value = json.loads(value)
        except json.JSONDecodeError:
            return False
    if isinstance(value, list):
        return any(payload_declares_failure(item) for item in value)
    if not isinstance(value, dict):
        return False
    if value.get("is_error") is True or value.get("isError") is True or value.get("error"):
        return True
    if value.get("success") is False or value.get("ok") is False:
        return True
    for key in ("status", "phase", "state", "result"):
        item = value.get(key)
        if isinstance(item, str) and item.lower() in TOOL_FAILURE_STATUSES:
            return True
    return any(
        payload_declares_failure(value.get(key))
        for key in (*RESULT_PAYLOAD_KEYS, "details", "text")
    )


def _tool_records(host: str, stdout_path: Path) -> Iterator[tuple[SkyToolCall, object]]:
    """Only direct host calls can bind a particular result to a sky-cua tool."""
    started: dict[tuple[str, str], object] = {}
    for event in _events(stdout_path):
        if host == "pi":
            name = event.get("toolName")
            if not isinstance(name, str) or not name.startswith(PI_TOOL_PREFIX):
                continue
            tool = name.removeprefix(PI_TOOL_PREFIX)
            key = (tool, str(event.get("toolCallId")))
            if event.get("type") == "tool_execution_start":
                started[key] = event.get("args")
                continue
            if event.get("type") != "tool_execution_end":
                continue
            arguments = started.pop(key, None)
            output = event.get("result")
            result = _as_dict(output)
            succeeded = (
                event.get("isError") is False
                and any(result.get(key) for key in RESULT_PAYLOAD_KEYS)
                and not payload_declares_failure(event)
            )
        elif host == "opencode" and event.get("type") == "tool_use":
            part = _as_dict(event.get("part"))
            name = part.get("tool")
            prefix = f"{OPENCODE_SERVER}_"
            if not isinstance(name, str) or not name.startswith(prefix):
                continue
            tool = name.removeprefix(prefix)
            state = _as_dict(part.get("state"))
            arguments = state.get("input")
            output = state.get("output")
            succeeded = (
                state.get("status") == "completed"
                and isinstance(output, str)
                and bool(output.strip())
                and not payload_declares_failure(state)
                and not payload_declares_failure(_as_dict(state.get("metadata")).get("content"))
            )
        else:
            continue
        operation = _as_dict(arguments).get("operation")
        yield (
            SkyToolCall(tool, operation if isinstance(operation, str) else None, succeeded),
            output,
        )


def sky_tool_calls(host: str, stdout_path: Path) -> tuple[SkyToolCall, ...]:
    """Record the outcome and operation without retaining input or output."""
    return tuple(call for call, _ in _tool_records(host, stdout_path))


def sky_tool_results(host: str, stdout_path: Path, tool: str) -> Iterator[object]:
    for call, result in _tool_records(host, stdout_path):
        if call.succeeded and call.tool == tool:
            yield result
