"""Fail closed for callers that still expect a prompt-based OpenCode preflight.

The host adapter must verify the provider catalog before launching an agent.
A configured candidate alone cannot establish that the route is available.
"""

from __future__ import annotations

from dataclasses import dataclass

from _model_profiles import ModelPolicyError, model_candidates, resolve_model

DEFAULT_FALLBACK_ANCHOR_MODELS = model_candidates("fallback_anchor")


@dataclass(frozen=True)
class ModelProbeResult:
    model: str
    ok: bool
    reason: str
    elapsed_s: float


def select_working_model(
    candidates: list[str] | tuple[str, ...],
) -> tuple[str | None, list[ModelProbeResult]]:
    try:
        resolve_model("opencode", *candidates)
    except ModelPolicyError:
        reason = "conflicting_override"
    else:
        reason = "provider_verification_required"
    return None, [ModelProbeResult(DEFAULT_FALLBACK_ANCHOR_MODELS[0], False, reason, 0)]


def format_probe_table(results: list[ModelProbeResult]) -> str:
    return "\n".join(f"  {result.model}  {result.reason}" for result in results)
