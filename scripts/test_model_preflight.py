"""Fallback-anchor smoke preflight never sends diagnostic prompts."""

from __future__ import annotations

import subprocess

import pytest

import live_fallback_anchor_smoke
from _model_preflight import (
    DEFAULT_FALLBACK_ANCHOR_MODELS,
    ModelProbeResult,
    select_working_model,
)


def test_run_fallback_anchor_smoke_uses_preflight_selected_model(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """When no --model is given for opencode, the fixture asks pre-flight and
    passes the selected model into run_agent instead of a hardcoded default.
    """
    used_models: list[str | None] = []

    class FakeLaunchProcess:
        def poll(self) -> int | None:
            return None

        def terminate(self) -> None:
            return None

    def fake_run_agent(
        agent: str,
        _prompt: str,
        artifact_dir,
        *,
        model: str | None = None,
        **_kwargs: object,
    ):
        used_models.append(model)
        stdout = artifact_dir / f"{agent}.stdout.log"
        stdout.write_text(
            '{"type": "tool_result", "result": {"elements": [{"element_index": 0, '
            '"role": "window", "state_flags": ["vision_anchor"]}]}}\n',
            encoding="utf-8",
        )
        return live_fallback_anchor_smoke.subprocess.CompletedProcess([agent], returncode=0)

    def fake_select_working_model(candidates, **_kwargs):
        assert list(candidates) == list(DEFAULT_FALLBACK_ANCHOR_MODELS)
        return candidates[0], [ModelProbeResult(candidates[0], True, "ok", 0.2)]

    monkeypatch.setattr(live_fallback_anchor_smoke, "make_artifact_dir", lambda *_args: tmp_path)
    monkeypatch.setattr(
        live_fallback_anchor_smoke.subprocess, "Popen", lambda *_a, **_k: FakeLaunchProcess()
    )
    monkeypatch.setattr(live_fallback_anchor_smoke, "run_agent", fake_run_agent)
    monkeypatch.setattr(live_fallback_anchor_smoke.time, "sleep", lambda *_a: None)
    monkeypatch.setattr(live_fallback_anchor_smoke, "kill_fallback_anchor_mpv", lambda: None)
    monkeypatch.setattr(
        live_fallback_anchor_smoke, "select_working_model", fake_select_working_model
    )

    exit_code = live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="opencode")

    assert exit_code == 0
    assert used_models == [DEFAULT_FALLBACK_ANCHOR_MODELS[0]]


def test_run_fallback_anchor_smoke_fails_early_when_no_model_reachable(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """No candidate model reachable: fail before launching mpv or the agent."""
    launched: list[str] = []

    def fake_select_working_model(candidates, **_kwargs):
        return None, [ModelProbeResult(model, False, "no_credits", 0.1) for model in candidates]

    def fake_popen(*_args, **_kwargs):
        launched.append("mpv")
        raise AssertionError("mpv should not be launched when pre-flight finds no model")

    def fake_run_agent(*_args, **_kwargs):
        raise AssertionError("agent should not be launched when pre-flight finds no model")

    monkeypatch.setattr(live_fallback_anchor_smoke, "make_artifact_dir", lambda *_args: tmp_path)
    monkeypatch.setattr(live_fallback_anchor_smoke.subprocess, "Popen", fake_popen)
    monkeypatch.setattr(live_fallback_anchor_smoke, "run_agent", fake_run_agent)
    monkeypatch.setattr(
        live_fallback_anchor_smoke, "select_working_model", fake_select_working_model
    )

    exit_code = live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="opencode")

    assert exit_code == 1
    assert launched == []


def test_run_fallback_anchor_smoke_honors_explicit_model_skips_preflight(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    preflight_calls: list[object] = []
    used_models: list[str | None] = []

    class FakeLaunchProcess:
        def poll(self) -> int | None:
            return None

        def terminate(self) -> None:
            return None

    def fake_run_agent(
        agent: str,
        _prompt: str,
        artifact_dir,
        *,
        model: str | None = None,
        **_kwargs: object,
    ):
        used_models.append(model)
        stdout = artifact_dir / f"{agent}.stdout.log"
        stdout.write_text(
            '{"type": "tool_result", "result": {"elements": [{"element_index": 0, '
            '"role": "window", "state_flags": ["vision_anchor"]}]}}\n',
            encoding="utf-8",
        )
        return live_fallback_anchor_smoke.subprocess.CompletedProcess([agent], returncode=0)

    def fake_select_working_model(*args, **kwargs):
        preflight_calls.append((args, kwargs))
        raise AssertionError("pre-flight must be skipped when --model is explicit")

    monkeypatch.setattr(live_fallback_anchor_smoke, "make_artifact_dir", lambda *_args: tmp_path)
    monkeypatch.setattr(
        live_fallback_anchor_smoke.subprocess, "Popen", lambda *_a, **_k: FakeLaunchProcess()
    )
    monkeypatch.setattr(live_fallback_anchor_smoke, "run_agent", fake_run_agent)
    monkeypatch.setattr(live_fallback_anchor_smoke.time, "sleep", lambda *_a: None)
    monkeypatch.setattr(live_fallback_anchor_smoke, "kill_fallback_anchor_mpv", lambda: None)
    monkeypatch.setattr(
        live_fallback_anchor_smoke, "select_working_model", fake_select_working_model
    )

    exit_code = live_fallback_anchor_smoke.run_fallback_anchor_smoke(
        agent="opencode", model=DEFAULT_FALLBACK_ANCHOR_MODELS[0]
    )

    assert exit_code == 0
    assert preflight_calls == []
    assert used_models == [DEFAULT_FALLBACK_ANCHOR_MODELS[0]]


def test_run_fallback_anchor_smoke_pi_agent_skips_preflight(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Pi selects its own route without probing OpenCode."""

    def fake_select_working_model(*_args, **_kwargs):
        raise AssertionError("pre-flight must not run for the pi agent")

    class FakeLaunchProcess:
        def poll(self) -> int | None:
            return None

        def terminate(self) -> None:
            return None

    def fake_run_agent(agent: str, _prompt: str, artifact_dir, **_kwargs: object):
        stdout = artifact_dir / f"{agent}.stdout.log"
        stdout.write_text(
            '{"type": "tool_result", "result": {"elements": [{"element_index": 0, '
            '"role": "window", "state_flags": ["vision_anchor"]}]}}\n',
            encoding="utf-8",
        )
        return live_fallback_anchor_smoke.subprocess.CompletedProcess([agent], returncode=0)

    monkeypatch.setattr(live_fallback_anchor_smoke, "make_artifact_dir", lambda *_args: tmp_path)
    monkeypatch.setattr(
        live_fallback_anchor_smoke.subprocess, "Popen", lambda *_a, **_k: FakeLaunchProcess()
    )
    monkeypatch.setattr(live_fallback_anchor_smoke, "run_agent", fake_run_agent)
    monkeypatch.setattr(live_fallback_anchor_smoke.time, "sleep", lambda *_a: None)
    monkeypatch.setattr(live_fallback_anchor_smoke, "kill_fallback_anchor_mpv", lambda: None)
    monkeypatch.setattr(
        live_fallback_anchor_smoke, "select_working_model", fake_select_working_model
    )

    exit_code = live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="pi")

    assert exit_code == 0


def test_no_candidate_prompts(monkeypatch: pytest.MonkeyPatch) -> None:
    calls = []

    def record(*args, **kwargs):
        calls.append(args[0])
        return subprocess.CompletedProcess(args[0], 0, '{"type":"text"}', "")

    monkeypatch.setattr(subprocess, "run", record)
    for candidates in (
        DEFAULT_FALLBACK_ANCHOR_MODELS,
        [*DEFAULT_FALLBACK_ANCHOR_MODELS, "stale"],
        [],
    ):
        selected, results = select_working_model(candidates)
        assert selected is None
        assert all(not result.ok for result in results)
    assert calls == []
