from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest

import live_hermes_mcp_smoke


def _result(stdout: str, stderr: str = "", returncode: int = 0) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(["hermes"], returncode, stdout, stderr)


def test_transport_requires_connected_and_nonzero_tool_discovery() -> None:
    live_hermes_mcp_smoke.require_transport_success(
        "node_repl", _result("✓ Connected (10ms)\n✓ Tools discovered: 3\n")
    )

    with pytest.raises(RuntimeError, match="hermes mcp test node_repl failed"):
        live_hermes_mcp_smoke.require_transport_success(
            "node_repl", _result("Unknown MCP server: node_repl\n")
        )


def _events() -> list[dict[str, object]]:
    return [
        {"type": "system", "subtype": "init", "model": "fixture"},
        {
            "type": "tool_use",
            "name": STATUS,
            "tool_call_id": "a",
            "input": {"component": "session_presence"},
        },
        {
            "type": "tool_result",
            "name": STATUS,
            "tool_call_id": "a",
            "is_error": False,
            "output": json.dumps(
                {"structuredContent": {"branch": "session_presence", "tool": "status"}}
            ),
        },
        {
            "type": "tool_use",
            "name": NODE,
            "tool_call_id": "b",
            "input": {"title": "Hermes Sky CUA acceptance", "code": CODE},
        },
        {
            "type": "tool_result",
            "name": NODE,
            "tool_call_id": "b",
            "is_error": False,
            "output": json.dumps({"result": json.dumps(EVIDENCE)}),
        },
        {"type": "text", "text": "prompt and tool previews are not evidence"},
        {"type": "result", "exit_code": 0, "text": EVIDENCE["invocation_id"]},
    ]


STATUS = "mcp__sky_cua__status"
NODE = "mcp__node_repl__js"
CODE = "var nonce = 'fixture-nonce'"
EVIDENCE = {"nonce": "fixture-nonce", "invocation_id": "d01f5b84-cc50-4403-aaf4-e4f8c1f26e42"}


def _verify(events: list[dict[str, object]]) -> str:
    return live_hermes_mcp_smoke.require_agent_evidence(
        "\n".join(map(json.dumps, events)), code=CODE, evidence=EVIDENCE
    )


def test_agent_evidence_uses_completed_stream_results() -> None:
    assert _verify(_events()) == EVIDENCE["invocation_id"]


@pytest.mark.parametrize(
    ("index", "patch"),
    [
        (1, {"input": {"component": "browser"}}),
        (2, {"name": NODE}),
        (2, {"output": '{"structuredContent":{"tool":"status","branch":"browser"}}'}),
        (2, {"is_error": True}),
        (3, {"input": {"title": "wrong", "code": CODE}}),
        (3, {"input": {"title": "Hermes Sky CUA acceptance", "code": CODE + " changed"}}),
        (4, {"output": '{"result":"{}"}'}),
        (4, {"output": '{"isError":true}'}),
        (4, {"tool_call_id": "a"}),
        (6, {"text": "different"}),
        (6, {"exit_code": 1}),
    ],
)
def test_agent_evidence_rejects_bad_stream_event(index: int, patch: dict[str, object]) -> None:
    events = _events()
    events[index].update(patch)
    with pytest.raises(RuntimeError):
        _verify(events)


def test_agent_evidence_requires_exact_call_sequence() -> None:
    events = _events()
    for bad in (
        events[:2] + events[3:],
        events[:-1],
        [*events, events[-1]],
        [{"type": "tool_use", "name": "write_file"}, *events],
    ):
        with pytest.raises(RuntimeError):
            _verify(bad)


def test_freshness_uses_hermes_configured_client(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    client = tmp_path / "sky-cua-client"
    monkeypatch.setattr(
        live_hermes_mcp_smoke,
        "run",
        lambda _command, *, timeout: _result(f'"{client}"\n'),
    )
    checked: list[Path] = []
    monkeypatch.setattr(
        live_hermes_mcp_smoke.deploy_freshness,
        "check_client_freshness",
        lambda path: live_hermes_mcp_smoke.deploy_freshness.Freshness(True, path, "fixture", ""),
    )
    monkeypatch.setattr(
        live_hermes_mcp_smoke.deploy_freshness,
        "assert_runtime_fresh",
        checked.append,
    )
    monkeypatch.setattr(
        live_hermes_mcp_smoke.deploy_freshness,
        "runtime_source_fingerprint",
        lambda: "fingerprint",
    )

    report = live_hermes_mcp_smoke.require_fresh_runtime("hermes", timeout=30)

    assert checked == [client]
    assert report == {
        "configured_client": str(client),
        "verified_client": str(client),
        "fresh": True,
        "source_fingerprint": "fingerprint",
    }
