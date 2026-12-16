"""Record CLI and app-server requests without loading a real host or credentials."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any
from unittest.mock import Mock

import pytest

import _agent_perf_judge as judge
import _app_server_harness as app
import _codex_exec as cli
from _model_profiles import TERRA_MODEL, ModelPolicyError

THREAD = "00000000-0000-0000-0000-000000000001"


@pytest.fixture
def home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    path = tmp_path / "codex-home"
    path.mkdir()
    monkeypatch.setattr(
        cli,
        "build_codex_exec_env",
        lambda: {"CODEX_HOME": str(path), "OPENAI_API_KEY": "synthetic", "T3_THREAD_ID": "test"},
    )
    monkeypatch.setattr(cli.subprocess, "run", Mock(side_effect=AssertionError("unexpected spawn")))
    monkeypatch.setattr(app, "prepare_chatgpt_plugin_test_home", lambda **_: path)
    monkeypatch.setattr(
        app, "CodexAppServerClient", Mock(side_effect=AssertionError("unexpected RPC"))
    )
    monkeypatch.setattr(judge, "prepare_judge_codex_home", lambda _: path)
    return path


def test_actor_artifacts_are_unique_and_accepted_by_the_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli, "REPO_ROOT", tmp_path)
    first = cli.make_artifact_dir("codex-cua")
    second = cli.make_artifact_dir("codex-cua")
    assert first != second
    assert first.name.isalnum() and second.name.isalnum()


def test_reject_unsafe_routes_before_launch(tmp_path: Path, home: Path) -> None:
    for runner in (cli.run_codex_exec, app.run_rich_app_server_turn):
        with pytest.raises(ModelPolicyError):
            runner(artifact_dir=tmp_path, prompt="fake", output_schema=tmp_path, model="old")
        with pytest.raises(ModelPolicyError):
            runner(
                artifact_dir=tmp_path,
                prompt="fake",
                output_schema=tmp_path,
                extra_env={"CODEX_MODEL": "old"},
            )
        with pytest.raises(ModelPolicyError):
            runner(
                artifact_dir=tmp_path,
                prompt="fake",
                output_schema=tmp_path,
                reasoning_effort="high",
            )
    for args in (["--model=old"], ["-c", 'model="old"'], ["--profile", "old"]):
        with pytest.raises(ModelPolicyError):
            cli.run_codex_exec(
                artifact_dir=tmp_path, prompt="fake", output_schema=tmp_path, extra_args=args
            )
    for config in ('model = "old"', 'model_provider = "unknown"', 'profile = "old"'):
        (home / "config.toml").write_text(config)
        for runner in (cli.run_codex_exec, app.run_rich_app_server_turn):
            with pytest.raises(ModelPolicyError):
                runner(artifact_dir=tmp_path, prompt="fake", output_schema=tmp_path)


def record_cli(
    monkeypatch: pytest.MonkeyPatch,
    model: str | None,
    *,
    rerouted: str | None = None,
    output_mode: str = "answer",
) -> list[list[str]]:
    calls: list[list[str]] = []

    def launch(argv, *, env, **_kwargs):
        calls.append(argv)
        assert argv[:3] == ["codex", "exec", "--json"]
        assert argv.count("--model") == 1
        assert argv[argv.index("--model") + 1] == TERRA_MODEL
        assert 'model_reasoning_effort="medium"' in argv
        assert "--ephemeral" not in argv
        assert f'review_model="{TERRA_MODEL}"' in argv
        assert "features.hooks=false" in argv and "agents.enabled=false" in argv
        assert 'model_reasoning_summary="none"' in argv
        assert "OPENAI_API_KEY" not in env and "T3_THREAD_ID" not in env
        output = Path(argv[argv.index("--output-last-message") + 1])
        if output_mode == "empty":
            output.touch()
        elif output_mode == "answer":
            output.write_text(
                json.dumps(
                    {"score": 100, "pass": True, "tool_names": ["synthetic"], "model": TERRA_MODEL}
                )
            )
        events = [
            {"type": "thread.started", "thread_id": THREAD},
            {"type": "item.completed", "item": {"type": "agent_message", "text": TERRA_MODEL}},
            {"type": "turn.completed"},
        ]
        if model is not None:
            session = Path(env["CODEX_HOME"]) / "sessions" / "2026" / "12" / "15"
            session.mkdir(parents=True, exist_ok=True)
            rows = [
                {"type": "session_meta", "payload": {"id": THREAD, "model_provider": "openai"}},
                {"type": "turn_context", "payload": {"model": model, "turn_id": "turn"}},
                {
                    "type": "token_usage_record",
                    "payload": {"thread_id": THREAD, "turn_id": "turn", "model": model},
                },
            ]
            if rerouted == "cli":
                events.insert(
                    1,
                    {
                        "type": "item.completed",
                        "item": {
                            "type": "error",
                            "message": f"model rerouted: {TERRA_MODEL} -> private",
                        },
                    },
                )
            if rerouted == "rollout":
                rows.append(
                    {
                        "type": "event_msg",
                        "payload": {"type": "model_reroute", "to_model": "private"},
                    }
                )
            (session / f"rollout-now-{THREAD}.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows)
            )
        return subprocess.CompletedProcess(
            argv, 0, "".join(json.dumps(e) + "\n" for e in events), ""
        )

    monkeypatch.setattr(cli.subprocess, "run", launch)
    return calls


@pytest.mark.parametrize(
    ("model", "rerouted", "verified"),
    [
        (TERRA_MODEL, None, True),
        ("private", None, False),
        (None, None, False),
        (TERRA_MODEL, "cli", False),
        (TERRA_MODEL, "rollout", False),
    ],
)
def test_cli_identity_and_probe(
    tmp_path: Path,
    home: Path,
    monkeypatch: pytest.MonkeyPatch,
    model: str | None,
    rerouted: str | None,
    verified: bool,
) -> None:
    calls = record_cli(monkeypatch, model, rerouted=rerouted)
    names, result = cli.probe_visible_tool_names(artifact_dir=tmp_path)
    assert len(calls) == 1
    assert (names == ["synthetic"]) is verified
    assert (result.exit_code == 0) is verified
    assert result.model_identity["verified"] is verified
    if rerouted:
        assert result.model_identity["reason"] == "model_rerouted"
    receipt = (result.artifact_dir / "model-identity.json").read_text()
    assert json.loads(receipt) == result.model_identity
    assert "private" not in receipt and "synthetic" not in receipt
    assert "List the exact" not in (result.artifact_dir / "metadata.json").read_text()


@pytest.mark.parametrize("output_mode", ["missing", "empty"])
def test_fresh_identity_without_an_answer_cannot_reuse_probe_output(
    tmp_path: Path, home: Path, monkeypatch: pytest.MonkeyPatch, output_mode: str
) -> None:
    probe = tmp_path / "tool-visibility-probe"
    probe.mkdir()
    (probe / "last-message.json").write_text('{"tool_names":["old"]}')
    record_cli(monkeypatch, TERRA_MODEL, output_mode=output_mode)
    names, result = cli.probe_visible_tool_names(artifact_dir=tmp_path)
    assert not names and result.exit_code != 0
    assert json.loads((probe / "metadata.json").read_text())["exit_code"] != 0


@pytest.mark.parametrize("effective", [TERRA_MODEL, "other", None])
def test_judge_requires_own_model(
    tmp_path: Path, home: Path, monkeypatch: pytest.MonkeyPatch, effective: str | None
) -> None:
    calls = record_cli(monkeypatch, effective)
    trace = tmp_path / "trace"
    trace.write_text("")
    verdict = judge.judge_transcript(
        transcript_path=trace,
        coverage_summary={"model_identity": {"verified": True}},
        last_message={},
        artifact_dir=tmp_path,
    )
    assert len(calls) == 1
    assert verdict["pass"] is (effective == TERRA_MODEL)
    assert verdict["model_identity"]["verified"] is verdict["pass"]


@pytest.mark.parametrize(
    ("model", "reroute", "status"),
    [
        (TERRA_MODEL, False, "completed"),
        ("private", False, "completed"),
        (None, False, "completed"),
        (TERRA_MODEL, True, "completed"),
        (TERRA_MODEL, False, "failed"),
        (TERRA_MODEL, False, "missing_answer"),
        (TERRA_MODEL, False, "other_turn"),
        (TERRA_MODEL, False, "other_thread"),
    ],
)
def test_app_server_requests(
    tmp_path: Path,
    home: Path,
    monkeypatch: pytest.MonkeyPatch,
    model: str | None,
    reroute: bool,
    status: str,
) -> None:
    rpc = Mock()
    rpc.send_request.side_effect = [1, 2, 3, 4]
    rpc.stderr_text.return_value = ""
    messages: list[dict[str, Any]] = [
        {"id": 1, "result": {}},
        {"id": 2, "result": {"data": [{"name": "computer-use"}]}},
        {"id": 3, "result": {"model": model, "modelProvider": "openai", "thread": {"id": THREAD}}},
        {"id": 4, "result": {"turn": {"id": "t"}}},
        *(
            [{"method": "model/rerouted", "params": {"threadId": THREAD, "toModel": "private"}}]
            if reroute
            else []
        ),
        {
            "method": "item/completed",
            "params": {
                "threadId": THREAD,
                "turnId": "t",
                "item": {"type": "agentMessage", "text": "{}"},
            },
        },
        {
            "method": "turn/completed",
            "params": {"threadId": THREAD, "turn": {"id": "t", "status": status}},
        },
    ]
    if status == "missing_answer":
        (tmp_path / "last-message.json").write_text('{"status":"from an older run"}')
        messages.pop(-2)
        messages[-1]["params"]["turn"]["status"] = "completed"
    elif status in ("other_turn", "other_thread"):
        messages[-2]["params"]["threadId" if status == "other_thread" else "turnId"] = "not-current"
        messages[-1]["params"]["turn"]["status"] = "completed"
    rpc.read_message.side_effect = messages
    server = Mock(return_value=rpc)
    monkeypatch.setattr(app, "CodexAppServerClient", server)
    schema = tmp_path / "schema.json"
    schema.write_text("{}")

    def run():
        return app.run_rich_app_server_turn(
            prompt=lambda _: "test", artifact_dir=tmp_path, output_schema=schema
        )

    if model != TERRA_MODEL or reroute:
        with pytest.raises(ModelPolicyError):
            run()
    elif status == "failed":
        with pytest.raises(RuntimeError, match="did not complete"):
            run()
    elif status in ("missing_answer", "other_turn", "other_thread"):
        with pytest.raises(RuntimeError, match="final agent message"):
            run()
    else:
        assert run().model_identity["verified"]
    argv = server.call_args.args[0]
    assert "features.hooks=false" in argv and "agents.enabled=false" in argv
    assert f'review_model="{TERRA_MODEL}"' in argv
    requests = dict(call.args for call in rpc.send_request.call_args_list)
    assert requests["thread/start"]["model"] == TERRA_MODEL
    assert requests["thread/start"]["allowProviderModelFallback"] is False
    if model == TERRA_MODEL:
        assert requests["turn/start"]["model"] == TERRA_MODEL
        assert requests["turn/start"]["effort"] == "medium"
    else:
        assert "turn/start" not in requests
    receipt = (tmp_path / "model-identity.json").read_text()
    assert json.loads(receipt)["verified"] is (
        model == TERRA_MODEL and not reroute and status == "completed"
    )
    assert "private" not in receipt


def test_retry_cannot_reuse_a_prior_rollout_or_switch_model(
    tmp_path: Path, home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = record_cli(monkeypatch, TERRA_MODEL)
    assert cli.probe_visible_tool_names(artifact_dir=tmp_path)[1].exit_code == 0
    assert len(calls) == 1
    calls = record_cli(monkeypatch, None)
    _, retry = cli.probe_visible_tool_names(artifact_dir=tmp_path)
    assert retry.exit_code and not retry.model_identity["verified"]
    with pytest.raises(ModelPolicyError):
        cli.probe_visible_tool_names(artifact_dir=tmp_path, model="other")
    assert len(calls) == 1


def test_unavailable_codex_does_not_trigger_fallback(
    tmp_path: Path, home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    run = Mock(return_value=subprocess.CompletedProcess([], 1, "", "private failure"))
    monkeypatch.setattr(cli.subprocess, "run", run)
    names, result = cli.probe_visible_tool_names(artifact_dir=tmp_path)
    assert result.exit_code and not result.model_identity["verified"] and not names
    run.assert_called_once()
    assert "private" not in (result.artifact_dir / "model-identity.json").read_text()


@pytest.mark.parametrize(
    "module_name",
    [
        "live_codex_exec_session_env_smoke",
        "live_codex_exec_text_readback_smoke",
        "live_app_server_session_env_smoke",
        "live_app_server_text_readback_smoke",
    ],
)
def test_linux_smoke_entrypoints_reject_stale_environment(
    tmp_path: Path, home: Path, monkeypatch: pytest.MonkeyPatch, module_name: str
) -> None:
    from importlib import import_module

    module = import_module(module_name)
    monkeypatch.setenv("SKY_CUA_SMOKE_CODEX_MODEL", "stale")
    monkeypatch.setattr(module, "close_dialog_if_running", lambda _: None)
    if "session_env" in module_name:
        monkeypatch.setattr(module, "make_artifact_dir", lambda _: tmp_path)
        monkeypatch.setattr(module, "import_current_env_to_systemd", lambda: None)
        monkeypatch.setattr(module, "run_session_env_dialog", lambda: None)
        monkeypatch.setattr(module, "stripped_desktop_env", lambda extra=None: extra or {})
    else:
        monkeypatch.setattr(module, "readback_artifact_dir", lambda: tmp_path)
        monkeypatch.setattr(module, "run_zenity_readback_dialog", lambda: None)
    if "codex_exec" in module_name:
        monkeypatch.setattr(module, "prepare_chatgpt_plugin_test_home", lambda **_: home)
    with pytest.raises(ModelPolicyError):
        module.main()


def test_judge_rejects_stale_home_before_replacing_config(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(judge, "DEFAULT_CODEX_HOME", tmp_path)
    (tmp_path / "auth.json").write_text("{}")
    home = tmp_path / "judge-codex-home"
    home.mkdir()
    (home / "config.toml").write_text('model = "stale"')
    with pytest.raises(ModelPolicyError):
        judge.prepare_judge_codex_home(tmp_path)
    assert not (home / "auth.json").exists()


@pytest.mark.parametrize(
    "change", [None, {"model": "other"}, {"turn_id": "stale"}, {"thread_id": "stale"}]
)
def test_usage_must_agree_with_the_current_turn(
    tmp_path: Path, change: dict[str, str] | None
) -> None:
    rows = [
        {"type": "session_meta", "payload": {"id": THREAD, "model_provider": "openai"}},
        {"type": "turn_context", "payload": {"turn_id": "t", "model": TERRA_MODEL}},
    ]
    if change:
        rows.append(
            {
                "type": "token_usage_record",
                "payload": {"thread_id": THREAD, "turn_id": "t", "model": TERRA_MODEL, **change},
            }
        )
    (tmp_path / f"rollout-now-{THREAD}.jsonl").write_text(
        "".join(json.dumps(row) + "\n" for row in rows)
    )
    stdout = (
        json.dumps({"type": "thread.started", "thread_id": THREAD}) + '\n{"type":"turn.completed"}'
    )
    assert not cli.exec_identity(stdout, tmp_path, set())["verified"]


@pytest.mark.parametrize(
    ("outcomes", "contexts", "verified"),
    [
        (["turn.completed"], ["t"], True),
        (["turn.completed"], ["t", "t"], True),
        ([], ["t"], False),
        (["turn.failed"], ["t"], False),
        (["turn.failed", "turn.completed"], ["t"], False),
        (["turn.completed", "turn.completed"], ["t"], False),
        (["turn.completed"], ["earlier", "t"], False),
        (["turn.completed"], ["t", "later"], False),
    ],
)
def test_one_completed_exec_turn_owns_usage(
    tmp_path: Path, outcomes: list[str], contexts: list[str], verified: bool
) -> None:
    events = [{"type": "thread.started", "thread_id": THREAD}]
    events.extend({"type": outcome} for outcome in outcomes)
    rows = [{"type": "session_meta", "payload": {"id": THREAD, "model_provider": "openai"}}]
    for turn_id in contexts:
        rows.append({"type": "turn_context", "payload": {"turn_id": turn_id, "model": TERRA_MODEL}})
        if turn_id == "t":
            rows.append(
                {
                    "type": "token_usage_record",
                    "payload": {"thread_id": THREAD, "turn_id": "t", "model": TERRA_MODEL},
                }
            )
    (tmp_path / f"rollout-now-{THREAD}.jsonl").write_text(
        "".join(json.dumps(row) + "\n" for row in rows)
    )
    stdout = "\n".join(json.dumps(event) for event in events)
    assert cli.exec_identity(stdout, tmp_path, set())["verified"] is verified
