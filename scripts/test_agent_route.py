"""Offline route tests against fake ``opencode`` and ``pi`` executables.

The fakes log every command line, so a test can prove the final host command and
that a blocked route never reached a prompt. No provider is contacted.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest

import _agent_mcp_smoke as smoke
import _agent_route as agent_route
import live_agent_mcp_smoke
import live_agentic_loop_smoke
import live_fallback_anchor_smoke
import live_phone_companion_setup_smoke as setup
import live_phone_workflow_smoke as workflow
from _model_profiles import TERRA_MODEL, ModelPolicyError

TERRA = "openai/gpt-6.1-terra"
PI_LIST = (
    "provider  model          context  max-out  thinking  images\n"
    "openai    gpt-6.1-terra  272K     128K     yes       {images}\n"
)
PI_READY = {"status": "ready", "provider": "openai", "authType": "oauth"}

# Answers come from a file beside the executable because the runner forwards only
# an allowlisted environment.
FAKE_CLI = """#!{python}
import json, pathlib, sys
root = pathlib.Path(__file__).parent
host = pathlib.Path(__file__).name
with (root / (host + ".calls")).open("a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
for prefix, code, output in json.loads((root / (host + ".json")).read_text()):
    if sys.argv[1 : 1 + len(prefix)] == prefix:
        sys.stdout.write(output)
        raise SystemExit(code)
raise SystemExit(97)
"""


class FakeHosts:
    def __init__(self, root: Path) -> None:
        self.bin = root / "bin"
        self.home = root / "home"
        self.bin.mkdir()
        self.home.mkdir()

    def install(self, host: str, answers: list[tuple[list[str], int, str]]) -> None:
        (self.bin / f"{host}.json").write_text(json.dumps(answers), encoding="utf-8")
        executable = self.bin / host
        executable.write_text(FAKE_CLI.format(python=sys.executable), encoding="utf-8")
        executable.chmod(0o755)

    def calls(self, host: str) -> list[list[str]]:
        log = self.bin / f"{host}.calls"
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    def prompts(self) -> list[list[str]]:
        return [
            call
            for host in ("opencode", "pi", "claude")
            for call in self.calls(host)
            if call[:1] == ["run"] or "-p" in call
        ]


@pytest.fixture
def hosts(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> FakeHosts:
    fake = FakeHosts(tmp_path)
    monkeypatch.setenv("PATH", f"{fake.bin}{os.pathsep}/usr/bin{os.pathsep}/bin")
    monkeypatch.setenv("HOME", str(fake.home))
    for host in ("OPENCODE", "PI", "CLAUDE"):
        monkeypatch.delenv(f"SKY_CUA_SMOKE_{host}_MODEL", raising=False)
    monkeypatch.delenv("SKY_CUA_SMOKE_KEEP_RAW_AGENT_LOG", raising=False)
    return fake


def opencode_answers(
    *,
    config: object = None,
    auth: object = None,
    models: str = f"openai/gpt-6.1-terra-fast\n{TERRA}\n",
    run: str = "",
    export: object = None,
) -> list[tuple[list[str], int, str]]:
    login = [{"id": "openai", "connections": [{"method": "oauth"}]}]
    return [
        (["debug", "config"], 0, json.dumps([{"info": {}}] if config is None else config)),
        (["auth", "list"], 0, json.dumps(login if auth is None else auth)),
        (["models"], 0, models),
        (["run"], 0, run),
        (["session", "export"], 0, json.dumps(export or {})),
    ]


def pi_answers(
    *, auth: object = None, auth_code: int = 0, listing: str | None = None, run: str = ""
) -> list[tuple[list[str], int, str]]:
    return [
        (["auth", "check"], auth_code, json.dumps(auth or PI_READY)),
        (["--no-extensions", "--list-models"], 0, listing or PI_LIST.format(images="yes")),
        (["--model"], 0, run),
    ]


def jsonl(*events: dict[str, Any]) -> str:
    return "".join(json.dumps(event) + "\n" for event in events)


def pi_message(model: str = "gpt-6.1-terra", provider: str = "openai") -> dict[str, Any]:
    return {
        "type": "message_end",
        "message": {"role": "assistant", "provider": provider, "model": model},
    }


def pi_tool(name: str, *, call: str = "1", failed: bool = False, **args: Any) -> str:
    return jsonl(
        {"type": "tool_execution_start", "toolCallId": call, "toolName": name, "args": args},
        {
            "type": "tool_execution_end",
            "toolCallId": call,
            "toolName": name,
            "isError": failed,
            "result": {"content": [{"type": "text", "text": "private window text"}]},
        },
    )


def opencode_run(*calls: dict[str, Any]) -> str:
    return jsonl(
        *(
            {
                "type": "tool_use",
                "sessionID": "ses_1",
                "part": {
                    "type": "tool",
                    "tool": call["tool"],
                    "state": {
                        "status": call["status"],
                        "input": call.get("input", {}),
                        "output": call.get("output", "private window text"),
                    },
                },
            }
            for call in calls
        ),
        {"type": "step_finish", "sessionID": "ses_1"},
    )


def opencode_export(*models: tuple[str, str]) -> dict[str, Any]:
    return {
        "messages": [
            {"type": "user"},
            *(
                {"type": "assistant", "model": {"providerID": provider, "id": model}}
                for provider, model in models
            ),
        ]
    }


# --- Final host commands -------------------------------------------------------


def test_opencode_command_and_config_leave_no_second_model(hosts: FakeHosts) -> None:
    hosts.install("opencode", opencode_answers())

    route = smoke.prepare_route("opencode")

    argv = agent_route.agent_argv(route, "PROMPT")
    assert argv[argv.index("--model") + 1] == TERRA
    assert argv[-1] == "PROMPT"
    config = json.loads(route.extra_env["OPENCODE_CONFIG_CONTENT"])
    assert (config["model"], config["small_model"]) == (TERRA, TERRA)
    assert config["agents"].pop("title") == {"disabled": True}
    assert {agent["model"] for agent in config["agents"].values()} == {TERRA}
    assert config["permissions"][0] == {"action": "*", "resource": "*", "effect": "deny"}
    assert config["mcp"]["servers"]["sky_cua"]["codemode"] is False
    assert not any(rule["action"] == "execute" for rule in config["permissions"])
    assert {"action": "plugin.use", "resource": "*", "effect": "deny"} in config["policies"]
    assert hosts.prompts() == []


def test_pi_command_loads_only_the_sky_cua_tools(hosts: FakeHosts) -> None:
    hosts.install("pi", pi_answers())

    argv = agent_route.agent_argv(smoke.prepare_route("pi"), "PROMPT")

    assert argv[argv.index("--model") + 1] == TERRA
    assert argv[argv.index("--tools") + 1] == "mcp__sky_cua__*"
    assert "--no-extensions" in argv
    assert [argv[i + 1] for i, arg in enumerate(argv) if arg == "--extension"] == ["builtin:mcp"]
    assert argv[-2:] == ["-p", "PROMPT"]
    assert hosts.prompts() == []


def test_bare_approved_name_resolves_to_the_host_id(hosts: FakeHosts) -> None:
    hosts.install("pi", pi_answers())
    assert smoke.prepare_route("pi", "gpt-6.1-terra").model == TERRA


# --- Blocked before any prompt -------------------------------------------------


@pytest.mark.parametrize(
    ("answers", "reason"),
    [
        (opencode_answers(auth=[]), "no openai account login"),
        (
            opencode_answers(auth=[{"id": "anthropic", "connections": [{"method": "oauth"}]}]),
            "no openai account login",
        ),
        (
            opencode_answers(auth=[{"id": "openai", "connections": [{"type": "env"}]}]),
            "not an API key",
        ),
        (
            opencode_answers(
                auth=[{"id": "openai", "connections": [{"method": "oauth"}, {"type": "env"}]}]
            ),
            "not an API key",
        ),
        (
            opencode_answers(config=[{"info": {"providers": {"openai": {"api": "x"}}}}]),
            "overrides the openai provider",
        ),
        (opencode_answers(config={"unexpected": True}), "unreadable configuration"),
        (opencode_answers(models="openai/gpt-6.1-terra-fast\n"), "not in the model catalog"),
        ([(["debug", "config"], 0, "not json")], "returned no JSON"),
        ([], "query exited 97"),
    ],
)
def test_opencode_route_blocks(
    hosts: FakeHosts, answers: list[tuple[list[str], int, str]], reason: str
) -> None:
    hosts.install("opencode", answers)
    with pytest.raises(ModelPolicyError, match=f"blocked: opencode: .*{reason}"):
        smoke.prepare_route("opencode")
    assert hosts.prompts() == []


@pytest.mark.parametrize(
    ("answers", "reason"),
    [
        (pi_answers(auth={"status": "missing"}, auth_code=1), "no openai account login"),
        (pi_answers(auth={**PI_READY, "authType": "api_key"}), "not an API key"),
        (pi_answers(auth={**PI_READY, "provider": "openai-codex"}), "not an API key"),
        (pi_answers(listing=PI_LIST.format(images="no")), "without image input"),
        (
            pi_answers(listing=PI_LIST.format(images="yes").replace("openai ", "openai-codex ")),
            "not in the model catalog",
        ),
        (pi_answers(listing="No models match\n"), "not in the model catalog"),
    ],
)
def test_pi_route_blocks(
    hosts: FakeHosts, answers: list[tuple[list[str], int, str]], reason: str
) -> None:
    hosts.install("pi", answers)
    with pytest.raises(ModelPolicyError, match=f"blocked: pi: .*{reason}"):
        smoke.prepare_route("pi")
    assert hosts.prompts() == []


@pytest.mark.parametrize(
    ("content", "reason"),
    [
        ('{"providers": {"openai": {"baseUrl": "http://x"}}}', "overrides the openai provider"),
        ("{broken", "unreadable models.json"),
        ('{"providers": null}', "unreadable models.json"),
    ],
)
def test_pi_route_blocks_stale_models_json(hosts: FakeHosts, content: str, reason: str) -> None:
    hosts.install("pi", pi_answers())
    models = hosts.home / ".pi" / "agent" / "models.json"
    models.parent.mkdir(parents=True)
    models.write_text(content, encoding="utf-8")
    with pytest.raises(ModelPolicyError, match=reason):
        smoke.prepare_route("pi")
    assert hosts.calls("pi") == []


@pytest.mark.parametrize("host", ["opencode", "pi", "claude"])
def test_override_attempts_never_start_the_host(
    hosts: FakeHosts, monkeypatch: pytest.MonkeyPatch, host: str
) -> None:
    for name in ("opencode", "pi", "claude"):
        hosts.install(name, [])
    with pytest.raises(ModelPolicyError):
        smoke.prepare_route(host, "openai/gpt-6.1-terra-fast")
    monkeypatch.setenv(f"SKY_CUA_SMOKE_{host.upper()}_MODEL", "other/model")
    with pytest.raises(ModelPolicyError):
        smoke.prepare_route(host)
    assert hosts.calls(host) == []


def test_missing_cli_is_blocked(hosts: FakeHosts) -> None:
    with pytest.raises(ModelPolicyError, match="CLI not found"):
        smoke.prepare_route("pi")


def test_route_error_never_repeats_host_output(hosts: FakeHosts) -> None:
    hosts.install("opencode", [(["debug", "config"], 3, "account secret@example.invalid")])
    with pytest.raises(ModelPolicyError) as caught:
        smoke.prepare_route("opencode")
    assert "secret" not in str(caught.value)


def test_provider_api_keys_never_reach_the_agent(
    hosts: FakeHosts, monkeypatch: pytest.MonkeyPatch
) -> None:
    for key in ("OPENAI_API_KEY", "OPENCODE_API_KEY", "ANTHROPIC_API_KEY", "PI_API_KEY"):
        monkeypatch.setenv(key, "dummy")
    assert not [key for key in smoke.agent_environment() if key.endswith("_API_KEY")]


# --- Runs: identity, tool evidence, report -------------------------------------


def run(host: str, tmp_path: Path) -> smoke.AgentRun:
    return smoke.run_agent(host, "PROMPT", tmp_path, gate_deploy=False)


def test_pi_run_reports_identity_and_calls_without_payloads(
    hosts: FakeHosts, tmp_path: Path
) -> None:
    transcript = (
        pi_tool("mcp__sky_cua__phone_connection", call="1", failed=True, operation="connect")
        + pi_tool("mcp__sky_cua__observe", call="2", surface="desktop")
        + pi_tool("mcp__other__observe", call="3")
        + jsonl(pi_message(), pi_message())
    )
    hosts.install("pi", pi_answers(run=transcript))

    proc = run("pi", tmp_path)

    assert proc.identity["verified"] is True
    assert proc.identity["host"] == "pi"
    assert proc.identity["effective_model"] == TERRA_MODEL
    assert proc.tool_calls == (
        agent_route.SkyToolCall("phone_connection", "connect", False),
        agent_route.SkyToolCall("observe", None, True),
    )
    assert len(hosts.prompts()) == 1
    assert "private window text" not in (tmp_path / "pi.stdout.log").read_text()
    assert not list(tmp_path.glob("*.raw.jsonl"))


def test_opencode_run_reads_identity_from_the_session_record(
    hosts: FakeHosts, tmp_path: Path
) -> None:
    transcript = opencode_run(
        {"tool": "sky_cua_observe", "status": "completed", "input": {"surface": "desktop"}},
        {"tool": "sky_cua_desktop_pointer", "status": "error", "input": {"operation": "click"}},
        {"tool": "other_observe", "status": "completed", "input": {}},
    )
    hosts.install(
        "opencode",
        opencode_answers(run=transcript, export=opencode_export(("openai", "gpt-6.1-terra"))),
    )

    proc = run("opencode", tmp_path)

    assert proc.identity["verified"] is True
    assert proc.tool_calls == (
        agent_route.SkyToolCall("observe", None, True),
        agent_route.SkyToolCall("desktop_pointer", "click", False),
    )
    assert ["session", "export", "--standalone", "ses_1"] in hosts.calls("opencode")
    assert "private window text" not in (tmp_path / "opencode.stdout.log").read_text()


@pytest.mark.parametrize(
    "messages",
    [
        [],
        [pi_message("gpt-6.1-terra-fast")],
        [pi_message(provider="openai-codex")],
        [pi_message(), pi_message("gpt-6-luna")],
        [pi_message("gpt-6-luna"), pi_message()],
        [{"type": "message_end", "message": {"role": "assistant", "model": "gpt-6.1-terra"}}],
    ],
)
def test_unconfirmed_model_fails_the_report(
    hosts: FakeHosts, tmp_path: Path, messages: list[dict[str, Any]]
) -> None:
    hosts.install("pi", pi_answers(run=pi_tool("mcp__sky_cua__observe") + jsonl(*messages)))

    proc = run("pi", tmp_path)
    result = smoke.write_result(tmp_path, "pi", proc, dialog_alive=False, extra={"ok": True})

    assert proc.identity["verified"] is False
    assert result["ok"] is False
    assert json.loads((tmp_path / "result.json").read_text())["model_identity"] == proc.identity


@pytest.mark.parametrize(
    "models", [(), (("openai", "gpt-6.1-terra"), ("openai", "gpt-6-luna-healthcare"))]
)
def test_opencode_unconfirmed_session_fails(
    hosts: FakeHosts, tmp_path: Path, models: tuple[tuple[str, str], ...]
) -> None:
    hosts.install("opencode", opencode_answers(run=opencode_run(), export=opencode_export(*models)))
    assert run("opencode", tmp_path).identity["verified"] is False


def test_route_for_another_host_is_refused(hosts: FakeHosts, tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="cannot run opencode"):
        smoke.run_agent("opencode", "PROMPT", tmp_path, route=agent_route.AgentRoute("pi", TERRA))


@pytest.mark.parametrize("host", ["pi", "opencode"])
@pytest.mark.parametrize(
    "payload",
    [
        None,
        "",
        {},
        {"content": []},
        {"isError": True},
        {"success": False},
        {"result": {"error": {"code": "denied"}}},
        {"structuredContent": {"ok": False}},
        {"content": [{"type": "text", "text": '{"success":false}'}]},
    ],
)
def test_failed_results_never_prove_a_tool_call(tmp_path: Path, host: str, payload: object) -> None:
    log = tmp_path / "call.jsonl"
    if host == "pi":
        name = "mcp__sky_cua__observe"
        text = jsonl(
            {"type": "tool_execution_start", "toolName": name, "toolCallId": "c1", "args": {}},
            {
                "type": "tool_execution_end",
                "toolName": name,
                "toolCallId": "c1",
                "isError": False,
                "result": payload,
            },
        )
    else:
        text = opencode_run({"tool": "sky_cua_observe", "status": "completed", "output": payload})
    log.write_text(text)
    calls = agent_route.sky_tool_calls(host, log)
    assert calls == (agent_route.SkyToolCall("observe", None, False),)
    assert list(agent_route.sky_tool_results(host, log, "observe")) == []


@pytest.mark.parametrize("source", ["route", "argument", "environment"])
def test_prepared_route_never_overrides_model_policy(
    hosts: FakeHosts, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source: str
) -> None:
    hosts.install("opencode", opencode_answers())
    route = smoke.prepare_route("opencode")
    if source == "route":
        route = agent_route.AgentRoute("opencode", "openai/other")
    if source == "environment":
        monkeypatch.setenv("SKY_CUA_SMOKE_OPENCODE_MODEL", "other")
    with pytest.raises(ModelPolicyError):
        smoke.run_agent(
            "opencode",
            "PROMPT",
            tmp_path,
            model="other" if source == "argument" else None,
            route=route,
            gate_deploy=False,
        )
    assert hosts.prompts() == []


def test_contradictory_pi_identity_fails(hosts: FakeHosts, tmp_path: Path) -> None:
    message = pi_message("different")
    message["message"]["responseModel"] = TERRA_MODEL
    hosts.install("pi", pi_answers(run=jsonl(message)))
    assert run("pi", tmp_path).identity["verified"] is False


def test_extra_opencode_session_fails(hosts: FakeHosts, tmp_path: Path) -> None:
    hosts.install(
        "opencode",
        opencode_answers(
            run=opencode_run() + jsonl({"type": "step_finish", "sessionID": "ses_2"}),
            export=opencode_export(("openai", TERRA_MODEL)),
        ),
    )
    assert run("opencode", tmp_path).identity["verified"] is False


def test_log_cleanup_on_evidence_error(
    hosts: FakeHosts, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    hosts.install("pi", pi_answers(run=jsonl(pi_message())))

    def broken(*_args: object) -> None:
        raise ValueError("malformed evidence")

    monkeypatch.setattr(smoke, "observed_identity", broken)
    with pytest.raises(ValueError, match="malformed evidence"):
        run("pi", tmp_path)
    assert not list(tmp_path.glob("*.raw.jsonl"))


# --- Callers -------------------------------------------------------------------


@pytest.fixture
def artifacts(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    path = tmp_path / "artifacts"
    path.mkdir()
    for module in (live_agent_mcp_smoke, live_fallback_anchor_smoke, setup, workflow):
        monkeypatch.setattr(module, "make_artifact_dir", lambda *_: path)
    return path


def forbid(*_args: object, **_kwargs: object) -> None:
    raise AssertionError("changed the desktop or device before the route was approved")


class HostQueriesOnly(subprocess.Popen[str]):
    def __init__(self, args: Any, *rest: Any, **kwargs: Any) -> None:
        if args[0] not in {"pi", "opencode"}:
            forbid()
        super().__init__(args, *rest, **kwargs)


@pytest.mark.parametrize(
    "start",
    [
        lambda: live_agent_mcp_smoke.run_wiring_check(agent="pi"),
        lambda: live_agent_mcp_smoke.run_fixture_smoke(agent="pi", fixture_name="zenity"),
        lambda: live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="pi"),
    ],
    ids=["wiring", "fixture", "fallback-anchor"],
)
def test_desktop_callers_block_before_opening_a_fixture(
    hosts: FakeHosts,
    artifacts: Path,
    monkeypatch: pytest.MonkeyPatch,
    start: Callable[[], int],
) -> None:
    hosts.install("pi", pi_answers(auth={"status": "missing"}, auth_code=1))
    monkeypatch.setattr("subprocess.Popen", HostQueriesOnly)

    assert start() == 1

    result = json.loads((artifacts / "result.json").read_text())
    assert result["ok"] is False
    assert "no openai account login" in result["blocked"]
    assert result["model_identity"]["verified"] is False
    assert hosts.prompts() == []


@pytest.mark.parametrize(
    ("argv", "code"),
    [(["--help"], 0), (["--agent", "claude"], 2), (["--model", "other/model"], 1)],
)
def test_fallback_anchor_command_checks_its_arguments(
    hosts: FakeHosts, artifacts: Path, monkeypatch: pytest.MonkeyPatch, argv: list[str], code: int
) -> None:
    monkeypatch.setattr("subprocess.Popen", HostQueriesOnly)
    command = [live_fallback_anchor_smoke.__file__, *argv]
    monkeypatch.setattr(sys, "argv", command)
    try:
        outcome = live_fallback_anchor_smoke.main()
    except SystemExit as stopped:
        outcome = stopped.code
    assert outcome == code
    assert hosts.prompts() == []
    assert artifacts.exists()


def test_wiring_check_rejects_input_actions(
    hosts: FakeHosts, artifacts: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(smoke, "assert_runtime_fresh", lambda _path: None)
    key = pi_tool("mcp__sky_cua__desktop_keyboard", operation="press_key")
    for transcript in (key, key + pi_tool("mcp__sky_cua__observe")):
        hosts.install("pi", pi_answers(run=transcript + jsonl(pi_message())))
        assert live_agent_mcp_smoke.run_wiring_check(agent="pi") == 1
    assert json.loads((artifacts / "result.json").read_text())["ok"] is False


def test_wiring_check_passes_on_host_recorded_call(
    hosts: FakeHosts, artifacts: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(smoke, "assert_runtime_fresh", lambda _path: None)
    hosts.install("pi", pi_answers(run=pi_tool("mcp__sky_cua__doctor") + jsonl(pi_message())))
    assert live_agent_mcp_smoke.run_wiring_check(agent="pi") == 0

    hosts.install(
        "pi", pi_answers(run=pi_tool("mcp__sky_cua__doctor", failed=True) + jsonl(pi_message()))
    )
    assert live_agent_mcp_smoke.run_wiring_check(agent="pi") == 1
    assert json.loads((artifacts / "result.json").read_text())["tool_evidence"] is False


@pytest.mark.parametrize("agent", ["pi", "claude"])
def test_phone_callers_block_before_touching_the_device(
    hosts: FakeHosts, artifacts: Path, monkeypatch: pytest.MonkeyPatch, agent: str
) -> None:
    hosts.install("pi", pi_answers(auth={"status": "missing"}, auth_code=1))
    for module in (setup, workflow):
        monkeypatch.setattr(module, "adb_binary", forbid)

    results = [
        *setup.run_setup_smoke(setup.SetupSmokeOptions(agent=agent), emit=lambda _: None),
        *workflow.run_workflow_smoke(
            workflow.WorkflowSmokeOptions(agent=agent), emit=lambda _: None
        ),
    ]

    assert len(results) == 2
    assert all(result.failed and "blocked:" in result.detail for result in results)
    assert hosts.prompts() == []


def test_agentic_loop_default_agent_has_a_route() -> None:
    assert live_agentic_loop_smoke.DEFAULT_AGENT in {"pi", "opencode"}
