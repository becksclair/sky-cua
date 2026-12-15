"""Codex launch constraints and fresh host evidence for live smoke requests."""

from __future__ import annotations

import json
import tomllib
from pathlib import Path
from uuid import UUID

from _model_profiles import TERRA_MODEL, ModelPolicyError, model_identity, resolve_model
from _smoke_config import LIVE_SMOKE_REASONING_EFFORT

ModelIdentity = dict[str, str | bool | None]


def codex_policy_args() -> list[str]:
    """Disable auxiliary inference while preserving the installed CUA plugin."""
    settings = (
        f'review_model="{TERRA_MODEL}"',
        'approvals_reviewer="user"',
        'model_reasoning_summary="none"',
        'web_search="disabled"',
        "agents.enabled=false",
        "features.hooks=false",
        "features.guardian_approval=false",
        "features.multi_agent=false",
        "features.multi_agent_v2=false",
        "features.step_model_switching=false",
        "features.memories=false",
        "features.image_generation=false",
        "features.tool_suggest=false",
        "features.async_compaction=false",
        "features.remote_plugin=false",
        "features.apps=false",
    )
    return [arg for setting in settings for arg in ("-c", setting)]


def validate_codex_route(model: str, effort: str, env: dict[str, str]) -> str:
    """Check the final environment and active test home before contacting Codex."""
    model = resolve_model(
        "codex",
        model,
        env.get("SKY_CUA_SMOKE_CODEX_MODEL"),
        env.get("CODEX_MODEL"),
        env.get("CODEX_REVIEW_MODEL"),
        env.get("OPENAI_MODEL"),
        env.get("SKY_CUA_SMOKE_MODEL"),
    )
    if effort != LIVE_SMOKE_REASONING_EFFORT:
        raise ModelPolicyError("blocked: Codex acceptance requires medium reasoning effort")
    if any(env.get(k) for k in ("OPENAI_BASE_URL", "CODEX_PROFILE", "CODEX_MODEL_PROVIDER")):
        raise ModelPolicyError("blocked: unexpected Codex route override")
    validate_codex_home(Path(env["CODEX_HOME"]), model, effort)
    # A full parent environment can be supplied again by session-env smokes.
    # Only use the prepared ChatGPT home. Never inherit API billing or agent routing.
    for key in list(env):
        if key.startswith(("OPENAI_", "T3_", "OPENCODE_", "CODEX_")) and key not in (
            "CODEX_HOME",
            "CODEX_SANDBOX",
            "CODEX_SANDBOX_NETWORK_DISABLED",
        ):
            del env[key]
    return model


def validate_codex_home(home: Path, model: str, effort: str) -> None:
    config = home / "config.toml"
    if config.exists():
        settings = tomllib.loads(config.read_text())
        if (
            settings.get("model", model) != model
            or settings.get("review_model", model) != model
            or settings.get("model_reasoning_effort", effort) != effort
            or settings.get("model_provider", "openai") != "openai"
            or any(
                k in settings
                for k in ("profile", "model_providers", "openai_base_url", "model_catalog_json")
            )
        ):
            raise ModelPolicyError("blocked: conflicting Codex home configuration")


def write_identity(folder: Path, identity: ModelIdentity) -> None:
    (folder / "model-identity.json").write_text(json.dumps(identity, indent=2) + "\n")


def exec_identity(stdout: str, sessions: Path, existing: set[Path]) -> ModelIdentity:
    """Bind the exec thread to its new rollout. JSONL tool and agent text are untrusted."""
    missing = model_identity("codex", None)
    try:
        thread = None
        completed = False
        for line in stdout.splitlines():
            if not line.strip():
                continue
            event = json.loads(line)
            if event["type"] == "thread.started":
                if thread is not None:
                    return missing
                thread = str(UUID(event["thread_id"]))
            elif event["type"] == "turn.failed":
                return missing | {"reason": "turn_failed"}
            elif event["type"] == "turn.completed":
                if thread is None or completed:
                    return missing
                completed = True
            # Codex exec can exit zero and retain the original model in usage
            # even when it reports a reroute through a host error item.
            if event["type"] == "item.completed":
                item = event["item"]
                if item["type"] == "error" and item["message"].startswith("model rerouted:"):
                    return missing | {"reason": "model_rerouted"}
        if thread is None or not completed:
            return missing | {"reason": "turn_incomplete"}
        paths = set(sessions.rglob(f"rollout-*-{thread}.jsonl")) - existing
        if len(paths) != 1:
            return missing
        provider = None
        turn_id = None
        usage_model = None
        with paths.pop().open() as rollout:
            for line in rollout:
                row = json.loads(line)
                payload = row["payload"]
                if row["type"] == "session_meta":
                    if provider is not None or payload["id"] != thread:
                        return missing
                    provider = payload["model_provider"]
                elif row["type"] in ("turn_context", "token_usage_record"):
                    identity = model_identity("codex", payload["model"], provider=provider)
                    if not identity["verified"]:
                        return identity
                    if row["type"] == "turn_context":
                        # A single exec invocation can repeat its context, but
                        # usage for another turn cannot certify this prompt.
                        current = payload["turn_id"]
                        if (
                            not isinstance(current, str)
                            or not current
                            or turn_id not in (None, current)
                        ):
                            return missing
                        turn_id = current
                    elif (
                        turn_id and payload["turn_id"] == turn_id and payload["thread_id"] == thread
                    ):
                        usage_model = payload["model"]
                    else:
                        return missing
                elif row["type"] == "event_msg" and payload["type"] == "model_reroute":
                    return model_identity("codex", None, provider=provider) | {
                        "reason": "model_rerouted"
                    }
        return model_identity("codex", usage_model, provider=provider)
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        return missing
