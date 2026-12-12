from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

import _app_server_harness as harness
import live_app_server_text_readback_smoke as app_server
import live_codex_exec_text_readback_smoke as codex_exec
from _text_readback_smoke import (
    INITIAL_VALUE,
    REPLACEMENT_VALUE,
    TITLE,
    require_transcript_readback_values,
)


def observation(field: str, shot: str, value: str) -> dict[str, Any]:
    element = {
        "semantic_actions": ["set_value"],
        "supports_editable_text": True,
        "text": {"content": value},
        "value": value,
    }
    return {
        "type": "mcpToolCall" if field == "structuredContent" else "mcp_tool_call",
        "server": "computer-use",
        "tool": "observe",
        "status": "completed",
        "arguments": {"surface": "desktop", "window_title": TITLE},
        "result": {
            field: {
                "tool": "observe",
                "branch": "desktop",
                "result": {
                    "appshot_id": shot,
                    "action_snapshot": {"snapshot_id": "snapshot-" + shot},
                    "semantic_projection": {"elements": [element]},
                },
            }
        },
    }


@pytest.mark.parametrize("field", ["structuredContent", "structured_content"])
def test_clients_require_ordered_distinct_desktop_observations(tmp_path: Path, field: str) -> None:
    initial = observation(field, "a", INITIAL_VALUE)
    updated = observation(field, "b", REPLACEMENT_VALUE)
    require_transcript_readback_values([initial, updated], tmp_path)
    for wrong in (
        [updated, initial],
        [initial, observation(field, "a", REPLACEMENT_VALUE)],
        [initial, {**updated, "status": "failed"}],
        [initial, {**updated, "server": "other"}],
        [initial, {**updated, "arguments": {"window_title": "other"}}],
        [{"tool": "get_app_state", "arguments": [INITIAL_VALUE, REPLACEMENT_VALUE]}],
    ):
        with pytest.raises(RuntimeError):
            require_transcript_readback_values(wrong, tmp_path)

    element = updated["result"][field]["result"]["semantic_projection"]["elements"][0]
    element["text"]["content"] = INITIAL_VALUE
    with pytest.raises(RuntimeError):
        require_transcript_readback_values([initial, updated], tmp_path)


@pytest.mark.parametrize("client", [app_server, codex_exec])
def test_final_readback_prompt_and_cleanup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, client: Any
) -> None:
    auth = tmp_path / "codex-home" / "auth.json"
    auth.parent.mkdir()
    auth.write_text("test")
    monkeypatch.setattr(client, "readback_artifact_dir", lambda: tmp_path)
    monkeypatch.setattr(client, "run_zenity_readback_dialog", lambda: None)
    monkeypatch.setattr(client, "close_dialog_if_running", lambda _: None)
    owner = harness if client is app_server else client
    monkeypatch.setattr(owner, "prepare_chatgpt_plugin_test_home", lambda **_: auth.parent)

    def stop_before_launch(*args: Any, **kwargs: Any) -> None:
        if client is codex_exec:
            (tmp_path / "prompt.txt").write_text(kwargs["prompt"])
        raise RuntimeError("test stop")

    command = "CodexAppServerClient" if client is app_server else "run_codex_exec"
    monkeypatch.setattr(owner, command, stop_before_launch)
    with pytest.raises(RuntimeError, match="test stop"):
        client.main()
    assert not auth.exists()
    prompt = (tmp_path / "prompt.txt").read_text()
    assert prompt.count("plugin://") == 1
    assert "list_windows" not in prompt and "screenshot(" not in prompt
    assert "get_app_state" not in prompt
    assert all(name in prompt for name in ("observe", "desktop_set_value", "desktop_pointer"))
