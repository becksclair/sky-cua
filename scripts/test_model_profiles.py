from __future__ import annotations

import json
from pathlib import Path

import pytest

import _model_profiles


def test_runtime_harness_profiles_are_centralized_and_valid() -> None:
    codex = _model_profiles.model_profile("codex_exec")
    assert _model_profiles.model_profile("codex_cua") == codex
    assert _model_profiles.model_profile("performance_judge") == codex
    assert codex.reasoning_effort is not None
    assert _model_profiles.model_profile("opencode_mcp").reasoning_effort is None
    assert _model_profiles.model_profile("pi_mcp").reasoning_effort is None
    assert _model_profiles.model_profile("claude_mcp").reasoning_effort is None


def test_fallback_anchor_candidates_preserve_preference_order() -> None:
    candidates = _model_profiles.model_candidates("fallback_anchor")
    assert candidates
    assert len(candidates) == len(set(candidates))


def test_profile_shape_mismatch_fails_clearly() -> None:
    with pytest.raises(ValueError, match="defines candidates"):
        _model_profiles.model_profile("fallback_anchor")
    with pytest.raises(ValueError, match="defines one model"):
        _model_profiles.model_candidates("pi_mcp")
    with pytest.raises(KeyError, match="unknown model harness profile"):
        _model_profiles.model_profile("missing")


def test_profile_strings_are_normalized_and_collisions_fail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    profile_path = tmp_path / "model_profiles.yaml"
    profile_path.write_text(
        json.dumps(
            {
                "version": 1,
                "harnesses": {
                    " demo ": {"model": " model/id ", "reasoning_effort": " medium "},
                    "fallback": {"candidates": [" first ", " second "]},
                },
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(_model_profiles, "MODEL_PROFILES_PATH", profile_path)
    _model_profiles._load_harnesses.cache_clear()
    try:
        assert _model_profiles.model_profile("demo") == _model_profiles.ModelProfile(
            "model/id", "medium"
        )
        assert _model_profiles.model_candidates("fallback") == ("first", "second")

        profile_path.write_text(
            json.dumps(
                {
                    "version": 1,
                    "harnesses": {"demo": {"model": "one"}, " demo ": {"model": "two"}},
                }
            ),
            encoding="utf-8",
        )
        _model_profiles._load_harnesses.cache_clear()
        with pytest.raises(ValueError, match="duplicate normalized harness name"):
            _model_profiles.model_profile("demo")
    finally:
        _model_profiles._load_harnesses.cache_clear()


def test_runtime_scripts_do_not_duplicate_configured_model_ids() -> None:
    single_model_harnesses = (
        "codex_exec",
        "codex_cua",
        "performance_judge",
        "opencode_mcp",
        "pi_mcp",
        "claude_mcp",
    )
    model_ids = {_model_profiles.model_profile(harness).model for harness in single_model_harnesses}
    model_ids.update(_model_profiles.model_candidates("fallback_anchor"))

    scripts_dir = Path(__file__).parent
    for path in (*scripts_dir.rglob("*.py"), *scripts_dir.rglob("*.sh")):
        if path.name.startswith("test_") or "__pycache__" in path.parts:
            continue
        text = path.read_text(encoding="utf-8")
        duplicated = sorted(model for model in model_ids if model in text)
        assert not duplicated, (
            f"{path} duplicates model ids owned by model_profiles.yaml: {duplicated}"
        )


def test_only_terra_can_be_requested() -> None:
    terra = "gpt-6.1-terra"
    for harness in ("codex_exec", "codex_cua", "performance_judge"):
        assert _model_profiles.model_profile(harness) == _model_profiles.ModelProfile(
            terra, "medium"
        )
    for host in ("opencode", "pi"):
        assert _model_profiles.model_profile(f"{host}_mcp").model == f"openai/{terra}"
    assert _model_profiles.model_candidates("fallback_anchor") == (f"openai/{terra}",)


def test_deny_conflicting_overrides_and_unsupported_hosts(monkeypatch: pytest.MonkeyPatch) -> None:
    terra = _model_profiles.TERRA_MODEL
    for bad in (
        "",
        "jev-1.13",
        " " + terra,
        terra + "-fast",
        terra + "#variant",
        terra + ":thinking",
        f"other/{terra}",
    ):
        with pytest.raises(_model_profiles.ModelPolicyError):
            _model_profiles.resolve_model("codex", terra, bad)
    for host in ("claude", "unknown"):
        with pytest.raises(_model_profiles.ModelPolicyError):
            _model_profiles.resolve_model(host, terra)
    monkeypatch.setenv("SKY_CUA_SMOKE_PI_MODEL", "old-model")
    with pytest.raises(_model_profiles.ModelPolicyError):
        _model_profiles.resolve_model("pi", f"openai/{terra}")


def test_identity_requires_independent_evidence_and_sanitizes_unknown_values() -> None:
    terra = _model_profiles.TERRA_MODEL
    for host in ("codex", "pi", "opencode"):
        assert _model_profiles.model_identity(host, terra, provider="openai") == {
            "host": host,
            "provider": "openai",
            "requested_model": terra,
            "effective_model": terra,
            "verified": True,
            "reason": None,
        }
        for effective, provider in [
            (None, None),
            (terra, None),
            ("private", "openai"),
            (terra, "private"),
        ]:
            identity = _model_profiles.model_identity(host, effective, provider=provider)
            assert not identity["verified"] and identity["reason"]
            assert "private" not in json.dumps(identity)
    assert not _model_profiles.model_identity("claude", terra, provider="openai")["verified"]


@pytest.mark.parametrize(
    "profile",
    [
        "codex_exec",
        "performance_judge",
        "codex_cua",
        "opencode_mcp",
        "pi_mcp",
        "claude_mcp",
        "fallback_anchor",
    ],
)
def test_profile_drift_blocks_loading(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, profile: str
) -> None:
    raw = json.loads(_model_profiles.MODEL_PROFILES_PATH.read_text())
    target = raw["harnesses"][profile]
    if "candidates" in target:
        target["candidates"].append("stale")
    else:
        target["model"] = "stale"
    path = tmp_path / "model_profiles.yaml"
    path.write_text(json.dumps(raw))
    monkeypatch.setattr(_model_profiles, "MODEL_PROFILES_PATH", path)
    _model_profiles._load_harnesses.cache_clear()
    try:
        with pytest.raises(_model_profiles.ModelPolicyError):
            _model_profiles.model_profile("codex_exec")
    finally:
        _model_profiles._load_harnesses.cache_clear()
