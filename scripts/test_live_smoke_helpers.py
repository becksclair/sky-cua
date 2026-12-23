"""Tests for shared live-smoke configuration and desktop smoke helpers."""

from __future__ import annotations

import importlib
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import MagicMock, Mock

import pytest

import _agent_mcp_smoke
import _agent_perf_judge
import _cua_coverage
import _model_profiles
import live_agent_mcp_smoke
import live_agentic_loop_smoke
import live_desktop_smoke
import live_fallback_anchor_smoke
import live_portal_downgrade_smoke
import live_targeted_screenshot_smoke
import live_wayland_pointer_smoke
from _agent_route import AgentRoute
from _codex_exec import DEFAULT_MODEL, DEFAULT_REASONING_EFFORT
from _pointer_geometry import adjusted_origin_for_visible_monitor
from _smoke_config import LIVE_SMOKE_MODEL, LIVE_SMOKE_REASONING_EFFORT


def test_live_smoke_model_config_is_centralized() -> None:
    configured = _model_profiles.model_profile("codex_exec")
    assert configured.model == LIVE_SMOKE_MODEL
    assert configured.reasoning_effort == LIVE_SMOKE_REASONING_EFFORT
    assert DEFAULT_MODEL == LIVE_SMOKE_MODEL
    assert DEFAULT_REASONING_EFFORT == LIVE_SMOKE_REASONING_EFFORT


def test_agentic_loop_default_uses_tool_evidence_enforced_agent() -> None:
    assert live_agentic_loop_smoke.DEFAULT_AGENT in {"opencode", "pi"}
    assert set(live_agentic_loop_smoke.ACCEPTANCE_AGENTS) == {"opencode", "pi"}


def test_agent_smoke_fixtures_are_dialog_dismissal_flows() -> None:
    assert set(live_agent_mcp_smoke.FIXTURES) == {"kdialog", "zenity"}


def test_agentic_loop_fixture_choices_include_fallback_anchor() -> None:
    # fallback-anchor is a distinct flow (fallback-anchor proof, not a
    # dialog-dismiss task), so it stays out of FIXTURES but must still be a
    # selectable --fixture value.
    assert "fallback-anchor" in live_agentic_loop_smoke.FIXTURE_CHOICES
    assert set(live_agentic_loop_smoke.FIXTURE_CHOICES) == {
        "kdialog",
        "zenity",
        "fallback-anchor",
    }
    assert live_agentic_loop_smoke.DEFAULT_FIXTURE == "zenity"


def test_scroll_region_prefers_visible_scroll_pane_over_oversized_content() -> None:
    selected = live_desktop_smoke.find_scroll_region(
        {
            "elements": [
                {
                    "element_index": 21,
                    "role": "panel",
                    "name": "Scroll region",
                    "bounds": {"height": 1595},
                },
                {
                    "element_index": 20,
                    "role": "scroll pane",
                    "name": "Scroll region",
                    "bounds": {"height": 334},
                },
            ]
        }
    )
    assert selected["element_index"] == 20


def test_live_desktop_requires_top_level_appshot_capture_provenance() -> None:
    live_desktop_smoke.require_live_wayland_image_backend(
        {
            "capture_backend": "portal_pipe_wire",
            "image_backend": "portal_pipe_wire",
            "diagnostics": [],
        },
        "fixture",
    )

    with pytest.raises(RuntimeError, match="actual image backend"):
        live_desktop_smoke.require_live_wayland_image_backend(
            {"capture": {"image_backend": "portal_pipe_wire"}, "diagnostics": []},
            "legacy fixture",
        )


def test_live_desktop_normalizes_canonical_appshot_without_losing_fences() -> None:
    normalized = live_desktop_smoke.normalized_appshot(
        {
            "appshot_id": "appshot-1",
            "action_snapshot": {"snapshot_id": "snapshot-1"},
            "semantic_projection": {
                "elements": [{"element_index": 0}],
                "focused_app": {"name": "fixture"},
                "accessibility": {"backend": "atspi"},
            },
            "image_backend": "portal_pipe_wire",
        }
    )

    assert normalized["elements"] == [{"element_index": 0}]
    assert normalized["focused_app"] == {"name": "fixture"}
    assert normalized["accessibility"] == {"backend": "atspi"}
    assert normalized["snapshot_id"] == "snapshot-1"
    assert normalized["appshot_id"] == "appshot-1"
    assert live_desktop_smoke.appshot_action_fences(normalized) == {
        "appshot_id": "appshot-1",
        "snapshot_id": "snapshot-1",
    }


def test_targeted_screenshot_click_carries_both_action_fences() -> None:
    arguments = live_targeted_screenshot_smoke.targeted_click_arguments(
        {
            "appshot_id": "appshot-1",
            "action_snapshot": {"snapshot_id": "snapshot-1"},
        },
        {"pixel_size": {"width": 1000, "height": 500}},
    )

    assert arguments == {
        "operation": "click",
        "appshot_id": "appshot-1",
        "snapshot_id": "snapshot-1",
        "x": 730.0,
        "y": 407.5,
    }


def test_mpv_launch_argv_idles_with_distinctive_title() -> None:
    argv = live_fallback_anchor_smoke.build_launch_argv()

    assert argv[0] == live_fallback_anchor_smoke.MPV_BIN
    assert "--idle" in argv
    assert "--force-window" in argv
    assert "--no-config" in argv
    expected_title_arg = f"--title={live_fallback_anchor_smoke.FIXTURE_WINDOW_TITLE}"
    assert expected_title_arg in argv


@pytest.mark.parametrize(
    ("payload", "expected"),
    [
        pytest.param(
            {
                "elements": [
                    {
                        "element_index": 0,
                        "role": "window",
                        "state_flags": ["vision_anchor", "physical_target"],
                    }
                ]
            },
            True,
            id="single_vision_anchor_window",
        ),
        pytest.param(
            {
                "elements": [
                    {
                        "element_index": 0,
                        "role": "window",
                        "state_flags": ["native_window_fallback", "physical_target"],
                    }
                ]
            },
            False,
            id="fallback_root_without_vision_anchor_flag",
        ),
        pytest.param(
            {
                "elements": [
                    {"element_index": 0, "role": "window", "state_flags": ["vision_anchor"]},
                    {"element_index": 1, "role": "push_button", "state_flags": ["focusable"]},
                ]
            },
            False,
            id="vision_anchor_plus_rich_atspi_child_is_not_fallback_only",
        ),
        pytest.param(
            {"elements": []},
            False,
            id="empty_elements",
        ),
        pytest.param(
            {"focused_app": {"name": "mpv"}},
            False,
            id="payload_without_elements_key",
        ),
        pytest.param(
            "not a dict",
            False,
            id="non_dict_payload",
        ),
        pytest.param(
            {
                "elements": [
                    {
                        "element_index": 0,
                        "role": "x11_leaf_region",
                        "state_flags": ["vision_anchor", "x11_fallback"],
                    }
                ]
            },
            True,
            id="native_fallback_role_other_than_window_still_counts",
        ),
    ],
)
def test_observe_payload_proves_fallback_table(payload: object, expected: bool) -> None:
    assert live_fallback_anchor_smoke.observe_payload_proves_fallback(payload) is expected


FALLBACK_PAYLOAD = {
    "elements": [
        {
            "element_index": 0,
            "role": "window",
            "state_flags": ["vision_anchor", "physical_target"],
        }
    ]
}
FALLBACK_SUMMARY = "role=window states=native_window_fallback,physical_target,vision_anchor,active"


def _pi_result(text: str, *, tool: str = "observe", failed: bool = False) -> dict[str, Any]:
    return {
        "type": "tool_execution_end",
        "toolName": f"mcp__sky_cua__{tool}",
        "isError": failed,
        "result": {"content": [{"type": "text", "text": text}]},
    }


def _opencode_result(
    text: str, *, tool: str = "observe", status: str = "completed"
) -> dict[str, Any]:
    return {
        "type": "tool_use",
        "part": {"tool": f"sky_cua_{tool}", "state": {"output": text, "status": status}},
    }


def _opencode_script(status: str) -> dict[str, Any]:
    calls = [{"tool": "sky_cua.observe", "status": "completed", "output": "no anchor"}]
    return {
        "type": "tool_use",
        "part": {
            "tool": "execute",
            "state": {
                "status": status,
                "output": FALLBACK_SUMMARY,
                "metadata": {"metadata": {"toolCalls": calls}},
            },
        },
    }


@pytest.mark.parametrize(
    ("agent", "event", "expected"),
    [
        ("pi", _pi_result(json.dumps(FALLBACK_PAYLOAD)), True),
        ("pi", _pi_result(FALLBACK_SUMMARY), True),
        ("opencode", _opencode_result(json.dumps(FALLBACK_PAYLOAD)), True),
        ("opencode", _opencode_result(FALLBACK_SUMMARY), True),
        ("pi", _pi_result("role=window states=focused"), False),
        ("pi", _pi_result(FALLBACK_SUMMARY, failed=True), False),
        ("pi", _pi_result(FALLBACK_SUMMARY, tool="doctor"), False),
        ("opencode", _opencode_result(FALLBACK_SUMMARY, status="error"), False),
        ("opencode", _opencode_script("completed"), False),
        ("opencode", _opencode_script("error"), False),
        (
            "opencode",
            _opencode_result(
                json.dumps({"elements": [{"role": "button", "name": FALLBACK_SUMMARY}]})
            ),
            False,
        ),
        ("pi", _pi_result(json.dumps({"elements": [], "title": FALLBACK_SUMMARY})), False),
        ("pi", _pi_result(json.dumps({"input": FALLBACK_PAYLOAD})), False),
        ("pi", _pi_result(json.dumps({"result": FALLBACK_PAYLOAD, "ok": False})), False),
        ("opencode", {"type": "text", "part": {"type": "text", "text": FALLBACK_SUMMARY}}, False),
        (
            "pi",
            {
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": FALLBACK_SUMMARY}],
                },
            },
            False,
        ),
    ],
)
def test_only_recorded_observe_results_prove_fallback(
    tmp_path: Path, agent: str, event: dict[str, Any], expected: bool
) -> None:
    log = tmp_path / "stdout.log"
    log.write_text(f"not json\n{json.dumps(event)}\n", encoding="utf-8")
    assert live_fallback_anchor_smoke.observe_results_prove_fallback(agent, log) is expected


def test_missing_log_does_not_prove_fallback(tmp_path: Path) -> None:
    missing = tmp_path / "missing.log"
    assert live_fallback_anchor_smoke.observe_results_prove_fallback("pi", missing) is False


def test_text_proves_fallback_true_on_real_captured_line() -> None:
    # Verbatim from a live opencode run: sky-cua's observe result logged as
    # the tool's TEXT-summary content block, with no structured JSON at all.
    line = (
        "... states=native_window_fallback,physical_target,vision_anchor,"
        "container,content_like,focused,active "
        "bounds=(563.0,336.0 652.0x394.0 DesktopLogical) ..."
    )
    assert live_fallback_anchor_smoke.text_proves_fallback(line) is True


def test_text_proves_fallback_false_without_native_window_fallback_flag() -> None:
    line = "... states=physical_target,vision_anchor,container,focused ..."
    assert live_fallback_anchor_smoke.text_proves_fallback(line) is False


def test_text_proves_fallback_false_without_vision_anchor_flag() -> None:
    line = "... states=native_window_fallback,physical_target,container,focused ..."
    assert live_fallback_anchor_smoke.text_proves_fallback(line) is False


def test_text_proves_fallback_false_without_either_flag() -> None:
    line = "... states=physical_target,container,content_like,focused,active ..."
    assert live_fallback_anchor_smoke.text_proves_fallback(line) is False


def test_text_proves_fallback_false_on_empty_or_garbage_text() -> None:
    assert live_fallback_anchor_smoke.text_proves_fallback("") is False
    assert live_fallback_anchor_smoke.text_proves_fallback("not a states line at all") is False


def test_kill_fallback_anchor_mpv_matches_command_line_markers(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    title = live_fallback_anchor_smoke.FIXTURE_WINDOW_TITLE
    pgrep_output = (
        f"1234 /usr/bin/mpv --idle --force-window --no-config --title {title}\n"
        f"1235 /usr/lib/mpv/helper --type=cache --parent-title={title}\n"
        "9999 /usr/bin/mpv --idle --force-window --title some-other-window\n"
    )
    killed_pids: list[int] = []

    def fake_run(argv: list[str], **_kwargs: object) -> object:
        assert argv == ["pgrep", "-af", "mpv"]
        return live_fallback_anchor_smoke.subprocess.CompletedProcess(
            argv, returncode=0, stdout=pgrep_output, stderr=""
        )

    def fake_kill(pid: int, _sig: int) -> None:
        killed_pids.append(pid)

    monkeypatch.setattr(live_fallback_anchor_smoke.subprocess, "run", fake_run)
    monkeypatch.setattr(live_fallback_anchor_smoke.os, "kill", fake_kill)

    live_fallback_anchor_smoke.kill_fallback_anchor_mpv()

    assert sorted(killed_pids) == [1234, 1235]


def test_kill_fallback_anchor_mpv_tolerates_missing_pgrep(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fake_run(*_args: object, **_kwargs: object) -> object:
        raise FileNotFoundError("pgrep")

    monkeypatch.setattr(live_fallback_anchor_smoke.subprocess, "run", fake_run)

    live_fallback_anchor_smoke.kill_fallback_anchor_mpv()  # must not raise


def test_run_fallback_anchor_smoke_rejects_agents_without_tool_evidence() -> None:
    with pytest.raises(ValueError, match="opencode or pi"):
        live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="claude")


def test_run_fallback_anchor_smoke_passes_when_fallback_proved(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _wire_fallback_anchor_smoke_fakes(
        tmp_path,
        monkeypatch,
        fallback_element_present=True,
    )

    assert live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="pi") == 0

    result = json.loads((tmp_path / "result.json").read_text(encoding="utf-8"))
    assert result["fallback_proved"] is True
    assert result["ok"] is True
    assert result["stdout"] is None and result["stderr"] is None
    assert not (tmp_path / "pi.stdout.log").exists()


def test_run_fallback_anchor_smoke_fails_without_fallback_evidence(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _wire_fallback_anchor_smoke_fakes(
        tmp_path,
        monkeypatch,
        fallback_element_present=False,
    )

    assert live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="pi") == 1

    result = json.loads((tmp_path / "result.json").read_text(encoding="utf-8"))
    assert result["fallback_proved"] is False
    assert result["ok"] is False


def test_run_fallback_anchor_smoke_fails_when_the_host_did_not_confirm_the_model(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _wire_fallback_anchor_smoke_fakes(
        tmp_path, monkeypatch, fallback_element_present=True, identity_confirmed=False
    )

    assert live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="pi") == 1

    result = json.loads((tmp_path / "result.json").read_text(encoding="utf-8"))
    assert result["fallback_proved"] is True
    assert result["model_identity"]["verified"] is False


def test_run_fallback_anchor_smoke_tears_down_mpv_process(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    teardown_calls: list[str] = []

    monkeypatch.setattr(
        live_fallback_anchor_smoke,
        "kill_fallback_anchor_mpv",
        lambda: teardown_calls.append("kill"),
    )
    _wire_fallback_anchor_smoke_fakes(
        tmp_path,
        monkeypatch,
        fallback_element_present=True,
        patch_teardown=False,
    )

    live_fallback_anchor_smoke.run_fallback_anchor_smoke(agent="pi")

    assert teardown_calls == ["kill"]


def _wire_fallback_anchor_smoke_fakes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    fallback_element_present: bool,
    identity_confirmed: bool = True,
    patch_teardown: bool = True,
) -> None:
    class FakeLaunchProcess:
        def poll(self) -> int | None:
            return None

        def terminate(self) -> None:
            return None

    def fake_run_agent(
        agent: str,
        _prompt: str,
        artifact_dir: Path,
        **_kwargs: object,
    ) -> object:
        stdout = artifact_dir / f"{agent}.stdout.log"
        payload = FALLBACK_PAYLOAD if fallback_element_present else {"elements": []}
        stdout.write_text(json.dumps(_pi_result(json.dumps(payload))) + "\n", encoding="utf-8")
        identity = _model_profiles.model_identity(
            agent, _model_profiles.TERRA_MODEL if identity_confirmed else None, provider="openai"
        )
        return _agent_mcp_smoke.AgentRun([agent], 0, identity=identity)

    monkeypatch.setattr(live_fallback_anchor_smoke, "make_artifact_dir", lambda *_args: tmp_path)
    monkeypatch.setattr(
        live_fallback_anchor_smoke.subprocess, "Popen", lambda *_a, **_k: FakeLaunchProcess()
    )
    monkeypatch.setattr(
        live_fallback_anchor_smoke,
        "prepare_route",
        lambda agent, _model: AgentRoute(agent, _model_profiles.TERRA_MODEL),
    )
    monkeypatch.setattr(live_fallback_anchor_smoke, "run_agent", fake_run_agent)
    monkeypatch.setattr(live_fallback_anchor_smoke.time, "sleep", lambda *_a: None)
    if patch_teardown:
        monkeypatch.setattr(live_fallback_anchor_smoke, "kill_fallback_anchor_mpv", lambda: None)


def test_agent_smoke_prompt_tells_agents_to_return_after_action() -> None:
    prompt = live_agent_mcp_smoke.build_agent_prompt(
        agent="opencode",
        fixture_title="sky-cua agent smoke",
        prompt_suffix="dismiss it by confirming OK",
    )

    assert "After a successful sky-cua action, return immediately" in prompt


def test_pointer_fixture_adjusts_origin_when_fullscreen_allocation_is_clipped() -> None:
    assert adjusted_origin_for_visible_monitor(
        origin_x=0,
        origin_y=0,
        allocation_width=1280,
        allocation_height=955,
        monitor_width=1280,
        monitor_height=800,
    ) == (0, -78)


def test_pointer_fixture_keeps_origin_when_allocation_fits_monitor() -> None:
    assert adjusted_origin_for_visible_monitor(
        origin_x=12,
        origin_y=34,
        allocation_width=1280,
        allocation_height=800,
        monitor_width=1280,
        monitor_height=800,
    ) == (12, 34)


def test_x11_click_target_falls_back_to_native_root_window() -> None:
    snapshot = {
        "appshot_id": "appshot-root-only",
        "snapshot_id": "snapshot-root-only",
        "elements": [
            {
                "bounds": {"height": 52.0, "width": 128.0, "x": 895.0, "y": 526.0},
                "element_index": 0,
                "parent_index": None,
                "role": "window",
                "state_flags": ["native_window_fallback", "physical_target"],
            }
        ],
    }

    target = live_desktop_smoke.pick_x11_click_target(snapshot)

    assert target["element_index"] == 0
    assert live_desktop_smoke.x11_click_arguments(snapshot, target) == {
        "appshot_id": "appshot-root-only",
        "snapshot_id": "snapshot-root-only",
        "x": 959.0,
        "y": 565.52,
    }


def test_x11_click_target_prefers_lowest_leaf_region_when_available() -> None:
    snapshot = {
        "appshot_id": "appshot-with-leaves",
        "snapshot_id": "snapshot-with-leaves",
        "elements": [
            {
                "bounds": {"height": 80.0, "width": 160.0, "x": 0.0, "y": 0.0},
                "element_index": 0,
                "parent_index": None,
                "role": "window",
                "state_flags": ["native_window_fallback"],
            },
            {
                "bounds": {"height": 20.0, "width": 80.0, "x": 10.0, "y": 10.0},
                "element_index": 1,
                "parent_index": 0,
                "role": "x11_leaf_region",
            },
            {
                "bounds": {"height": 16.0, "width": 64.0, "x": 20.0, "y": 44.0},
                "element_index": 2,
                "parent_index": 0,
                "role": "x11_action_region",
            },
        ],
    }

    target = live_desktop_smoke.pick_x11_click_target(snapshot)

    assert target["element_index"] == 2
    assert live_desktop_smoke.x11_click_arguments(snapshot, target) == {
        "appshot_id": "appshot-with-leaves",
        "snapshot_id": "snapshot-with-leaves",
        "element_index": 2,
    }
    live_desktop_smoke.require_x11_action_region_hints(snapshot, "X11")


def test_x11_action_region_hints_reject_root_only_snapshot() -> None:
    snapshot = {
        "snapshot_id": "snapshot-root-only",
        "elements": [
            {
                "bounds": {"height": 52.0, "width": 128.0, "x": 895.0, "y": 526.0},
                "element_index": 0,
                "parent_index": None,
                "role": "window",
                "state_flags": ["native_window_fallback", "physical_target"],
            }
        ],
    }

    with pytest.raises(RuntimeError, match="did not recover any child X11 regions"):
        live_desktop_smoke.require_x11_action_region_hints(snapshot, "X11")


def test_portal_downgrade_accepts_restored_session_diagnostic() -> None:
    diagnostics: list[dict[str, object]] = [
        {"code": "PipeWireStreamFailed"},
        {"code": "CaptureBackendDowngraded"},
        {"code": "PortalSessionRestored"},
    ]

    assert live_portal_downgrade_smoke.has_portal_session_diagnostic(diagnostics)
    assert live_portal_downgrade_smoke.diagnostic_codes(diagnostics) >= {
        "PipeWireStreamFailed",
        "CaptureBackendDowngraded",
    }


def test_portal_downgrade_summary_accepts_restored_session_text() -> None:
    summary = "Reused a persisted RemoteDesktop approval token for the combined portal session."

    assert live_portal_downgrade_smoke.summary_mentions_portal_session(summary)


def test_wayland_pointer_smoke_reads_diagnostics_of_each_action_shape() -> None:
    def grouped(tool: str, result: dict[str, Any]) -> dict[str, Any]:
        return {"structuredContent": {"tool": tool, "branch": tool, "result": result}}

    def outcome(*codes: str) -> dict[str, Any]:
        return {"success": True, "diagnostics": [{"code": code} for code in codes]}

    codes = live_wayland_pointer_smoke.action_diagnostic_codes

    verified = {"outcome": outcome("WindowFocusVerified"), "destination_appshot": None}
    assert codes(grouped("activate_window", verified)) == {"WindowFocusVerified"}

    # The destination AppShot's own diagnostics do not prove the activation.
    unverified = {"outcome": outcome(), "destination_appshot": outcome("WindowFocusVerified")}
    assert codes(grouped("activate_window", unverified)) == set()

    click = grouped("desktop_pointer", outcome("PortalEisInputUsed"))
    assert codes(click) == {"PortalEisInputUsed"}


def test_wayland_pointer_smoke_requires_gnome_eis_diagnostics() -> None:
    success = {
        "structuredContent": {
            "diagnostics": [{"code": "PortalEisInputUsed"}],
        },
    }
    live_wayland_pointer_smoke.require_gnome_eis_input_used(success, "click", is_gnome=True)
    live_wayland_pointer_smoke.require_gnome_eis_input_used(
        {"structuredContent": {"diagnostics": []}}, "click", is_gnome=False
    )

    fallback = {
        "structuredContent": {
            "diagnostics": [{"code": "PortalEisInputFallback"}],
        },
    }
    import os

    # Without SKY_CUA_REQUIRE_EIS, fallback is a warning, not a hard failure
    live_wayland_pointer_smoke.require_gnome_eis_input_used(fallback, "click", is_gnome=True)

    # With SKY_CUA_REQUIRE_EIS=1, fallback is a hard failure
    os.environ["SKY_CUA_REQUIRE_EIS"] = "1"
    with pytest.raises(RuntimeError, match="PortalEisInputFallback"):
        live_wayland_pointer_smoke.require_gnome_eis_input_used(fallback, "click", is_gnome=True)
    del os.environ["SKY_CUA_REQUIRE_EIS"]

    # Without SKY_CUA_REQUIRE_EIS, missing EIS is also a warning
    live_wayland_pointer_smoke.require_gnome_eis_input_used(
        {"structuredContent": {"diagnostics": []}}, "click", is_gnome=True
    )

    # With SKY_CUA_REQUIRE_EIS=1, missing EIS is a hard failure
    os.environ["SKY_CUA_REQUIRE_EIS"] = "1"
    with pytest.raises(RuntimeError, match="did not use GNOME RemoteDesktop EIS input"):
        live_wayland_pointer_smoke.require_gnome_eis_input_used(
            {"structuredContent": {"diagnostics": []}}, "click", is_gnome=True
        )
    del os.environ["SKY_CUA_REQUIRE_EIS"]


def test_pi_smoke_cwd_has_git_head() -> None:
    cwd = _agent_mcp_smoke.prepare_pi_smoke_cwd()
    try:
        assert (
            _agent_mcp_smoke.subprocess.run(
                ["git", "rev-parse", "--verify", "HEAD"],
                cwd=cwd,
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip()
            != ""
        )
    finally:
        _agent_mcp_smoke.shutil.rmtree(cwd, ignore_errors=True)


def test_pi_redactor_summarizes_ctx_execute_stdio_mcp_intent_without_evidence(
    tmp_path: Path,
) -> None:
    raw = tmp_path / "pi.raw.jsonl"
    redacted = tmp_path / "pi.stdout.log"
    raw.write_text(
        "\n".join(
            [
                json.dumps(
                    {
                        "type": "tool_execution_start",
                        "toolName": "ctx_execute",
                        "args": {
                            "language": "javascript",
                            "code": (
                                "spawn('/home/bex/.local/share/sky-cua/pi_mcp_wrapper.sh');"
                                "JSON.stringify({method:'tools/call',params:{name:'desktop_keyboard',"
                                "arguments:{operation:'press_key',key:'Enter'}}});"
                            ),
                        },
                    }
                ),
                json.dumps(
                    {
                        "type": "tool_execution_end",
                        "toolName": "ctx_execute",
                        "isError": False,
                        "result": {"stdout": "dismissed"},
                    }
                ),
            ]
        )
        + "\n",
        encoding="utf-8",
    )

    _agent_mcp_smoke.redact_pi_json_stdout(raw, redacted)

    text = redacted.read_text(encoding="utf-8")
    assert "pi_mcp_wrapper.sh" not in text
    assert "press_key" not in text
    assert "ctx_execute_mcp_intent" in text


def test_pi_redactor_rejects_ctx_execute_without_known_mcp_wrapper(tmp_path: Path) -> None:
    raw = tmp_path / "pi.raw.jsonl"
    redacted = tmp_path / "pi.stdout.log"
    raw.write_text(
        "\n".join(
            [
                json.dumps(
                    {
                        "type": "tool_execution_start",
                        "toolName": "ctx_execute",
                        "args": {
                            "language": "javascript",
                            "code": (
                                "require('child_process').spawn('xdotool', ['key', 'Enter']);"
                                "JSON.stringify({method:'tools/call',params:{name:'desktop_keyboard'}});"
                            ),
                        },
                    }
                ),
                json.dumps(
                    {
                        "type": "tool_execution_end",
                        "toolName": "ctx_execute",
                        "isError": False,
                        "result": {"stdout": "dismissed"},
                    }
                ),
            ]
        )
        + "\n",
        encoding="utf-8",
    )

    _agent_mcp_smoke.redact_pi_json_stdout(raw, redacted)

    assert "ctx_execute_mcp_intent" not in redacted.read_text(encoding="utf-8")


def test_pi_redactor_rejects_ctx_execute_with_generic_client_name_only(tmp_path: Path) -> None:
    raw = tmp_path / "pi.raw.jsonl"
    redacted = tmp_path / "pi.stdout.log"
    raw.write_text(
        "\n".join(
            [
                json.dumps(
                    {
                        "type": "tool_execution_start",
                        "toolName": "ctx_execute",
                        "args": {
                            "language": "javascript",
                            "code": (
                                "const note = 'sky-cua-client';"
                                "JSON.stringify({method:'tools/call',params:{name:'desktop_keyboard'}});"
                            ),
                        },
                    }
                ),
                json.dumps(
                    {
                        "type": "tool_execution_end",
                        "toolName": "ctx_execute",
                        "isError": False,
                        "result": {"stdout": "dismissed"},
                    }
                ),
            ]
        )
        + "\n",
        encoding="utf-8",
    )

    _agent_mcp_smoke.redact_pi_json_stdout(raw, redacted)

    assert "ctx_execute_mcp_intent" not in redacted.read_text(encoding="utf-8")


def _cua_call(call_id: str, tool: str, **arguments: Any) -> dict[str, Any]:
    return {
        "type": "mcp_tool_call",
        "id": call_id,
        "server": "computer-use",
        "tool": tool,
        "arguments": arguments,
        "status": "completed",
    }


def _full_coverage_calls() -> list[dict[str, Any]]:
    calls = [
        _cua_call("a1", "mcp__computer_use__observe", surface="desktop"),
        _cua_call("a2", "observe", surface="browser", tab_id="t1"),
        _cua_call("a3", "capture_desktop"),
        _cua_call("a4", "capture_screen", surface="browser", tab_id="t1"),
        _cua_call("a5", "activate_window", window_id="w1"),
        _cua_call("a6", "desktop_pointer", operation="click"),
        _cua_call("a7", "desktop_pointer", operation="secondary_click"),
        _cua_call("a8", "desktop_pointer", operation="drag"),
        _cua_call("a9", "desktop_keyboard", operation="type_text"),
        _cua_call("a10", "desktop_keyboard", operation="press_key"),
        _cua_call("a11", "desktop_semantic", operation="select"),
        _cua_call("a12", "desktop_action", operation="activate"),
        _cua_call("a13", "desktop_set_value", value="x"),
        _cua_call("a14", "desktop_scroll", direction="down"),
        _cua_call("a15", "browser_open"),
        _cua_call("a16", "browser_navigate", url="http://x"),
        _cua_call("a17", "browser_claim_tab", tab_id="t1"),
        _cua_call("a18", "browser_move_mouse", tab_id="t1"),
        _cua_call("a19", "browser_scroll", tab_id="t1"),
        _cua_call("a20", "browser_input", operation="click"),
        _cua_call("a21", "browser_input", operation="type_text"),
        _cua_call("a22", "browser_input", operation="press_key"),
    ]
    return calls


def test_cua_bare_tool_name_strips_namespaces() -> None:
    assert _cua_coverage.bare_tool_name("mcp__computer_use__observe") == "observe"
    assert _cua_coverage.bare_tool_name("sky_cua_desktop_pointer") == "desktop_pointer"
    assert _cua_coverage.bare_tool_name("browser_open") == "browser_open"


def test_cua_coverage_full_pass() -> None:
    report = _cua_coverage.analyze_coverage(_full_coverage_calls())
    assert report.missing_tools == []
    assert report.missing_operations == []
    assert report.missing_surfaces == []
    assert report.errors == []
    assert report.ok is True
    # observe was exercised on both surfaces.
    assert report.surfaces_seen["observe"] == ["browser", "desktop"]


def test_cua_coverage_reports_missing_and_errors() -> None:
    calls = [
        _cua_call("b1", "observe", surface="desktop"),
        _cua_call("b2", "desktop_pointer", operation="click"),
        {
            "type": "mcp_tool_call",
            "id": "b3",
            "server": "computer-use",
            "tool": "browser_open",
            "arguments": {},
            "status": "failed",
            "error": "BrowserBridgeDisconnected",
        },
    ]
    report = _cua_coverage.analyze_coverage(calls)
    assert report.ok is False
    # missing the bulk of required tools, the other pointer operations, browser surfaces.
    assert "capture_desktop" in report.missing_tools
    assert "desktop_pointer:drag" in report.missing_operations
    assert "capture_screen:browser" in report.missing_surfaces
    # browser_open never succeeds again, so the error is unrecovered and fatal.
    assert report.errors == [
        {"tool": "browser_open", "excerpt": "BrowserBridgeDisconnected", "recovered": False}
    ]
    assert report.unrecovered_errors == report.errors


def test_cua_coverage_recovered_error_does_not_fail_gate() -> None:
    # A transient error followed by a successful retry of the same operation is
    # recovery, not failure: it stays reported but does not flip ``ok``.
    calls = [
        *_full_coverage_calls(),
        {
            "type": "mcp_tool_call",
            "id": "drag-fail",
            "server": "computer-use",
            "tool": "desktop_pointer",
            "arguments": {"operation": "drag", "duration_ms": 500},
            "status": "failed",
            "error": "Invalid desktop_pointer request: duration_ms not in schema",
        },
        _cua_call("drag-retry", "desktop_pointer", operation="drag"),
    ]
    report = _cua_coverage.analyze_coverage(calls)
    assert report.errors == [
        {
            "tool": "desktop_pointer",
            "excerpt": "Invalid desktop_pointer request: duration_ms not in schema",
            "recovered": True,
        }
    ]
    assert report.unrecovered_errors == []
    assert report.ok is True
    assert "unrecovered" not in " ".join(report.problems())


def test_cua_coverage_merges_started_and_completed_items() -> None:
    # The started item carries the arguments (operation), the completed item the
    # status; coverage must union them rather than letting completed clobber args.
    started = {
        "type": "mcp_tool_call",
        "id": "c1",
        "server": "computer-use",
        "tool": "desktop_pointer",
        "arguments": {"operation": "drag"},
    }
    completed = {
        "type": "mcp_tool_call",
        "id": "c1",
        "server": "computer-use",
        "tool": "desktop_pointer",
        "status": "completed",
    }
    report = _cua_coverage.analyze_coverage([started, completed])
    assert report.operations_seen["desktop_pointer"] == ["drag"]
    assert report.tools_seen["desktop_pointer"] == 1


def test_condense_transcript_strips_images_and_records_errors(tmp_path: Path) -> None:
    image_blob = "B" * 5000
    events = [
        {
            "type": "item.started",
            "item": {
                "type": "mcp_tool_call",
                "id": "1",
                "server": "computer-use",
                "tool": "mcp__computer_use__capture_desktop",
                "arguments": {"surface": "desktop"},
            },
        },
        {
            "type": "item.completed",
            "item": {
                "type": "mcp_tool_call",
                "id": "1",
                "server": "computer-use",
                "tool": "mcp__computer_use__capture_desktop",
                "status": "completed",
                "result": {"content": [{"type": "image", "data": image_blob}]},
            },
        },
        {
            "type": "item.completed",
            "item": {
                "type": "mcp_tool_call",
                "id": "2",
                "server": "computer-use",
                "tool": "browser_open",
                "arguments": {},
                "status": "failed",
                "error": "BrowserBridgeDisconnected",
            },
        },
    ]
    transcript = tmp_path / "codex-output.jsonl"
    transcript.write_text("\n".join(json.dumps(event) for event in events) + "\n", encoding="utf-8")

    condensed = _agent_perf_judge.condense_transcript(transcript)

    serialized = json.dumps(condensed)
    assert image_blob not in serialized  # the dominant token sink is stripped
    by_tool = {entry["tool"]: entry for entry in condensed}
    assert by_tool["capture_desktop"]["status"] == "ok"
    assert by_tool["capture_desktop"]["arguments"]  # merged from the started item
    assert by_tool["browser_open"]["status"] == "error"
    assert by_tool["browser_open"]["error"] == "BrowserBridgeDisconnected"
    assert all("seq" in entry for entry in condensed)


def test_cua_transcript_requires_completed_plugin_calls() -> None:
    call = {
        "id": "action",
        "type": "mcp_tool_call",
        "server": "computer-use",
        "tool": "desktop_pointer",
    }
    start = json.dumps(
        {"type": "item.started", "item": {**call, "arguments": {"operation": "drag"}}}
    )
    end = json.dumps({"type": "item.completed", "item": {**call, "status": "completed"}})
    report = _cua_coverage.analyze_cua_transcript([start, end])
    assert report.tools_seen == {"desktop_pointer": 1}
    assert report.operations_seen == {"desktop_pointer": ["drag"]}
    assert not report.transcript_violations
    for invalid in (
        [start, start, end],
        [start, end.replace('"completed"', '"in_progress"')],
        [start, end, end],
        [start, end.replace("desktop_pointer", "desktop_keyboard")],
        [start.replace('"id": "action"', '"id": null'), end],
    ):
        assert _cua_coverage.analyze_cua_transcript(invalid).transcript_violations

    report = _cua_coverage.analyze_cua_transcript([start])
    assert not report.tools_seen and report.transcript_violations
    impostor = json.dumps({"type": "item.completed", "item": {**call, "server": "other"}})
    report = _cua_coverage.analyze_cua_transcript([impostor])
    assert not report.tools_seen and report.transcript_violations


def test_cua_transcript_rejects_shell_even_with_complete_coverage() -> None:
    lines = []
    for tool in _cua_coverage.REQUIRED_TOOLS:
        for operation in _cua_coverage.REQUIRED_OPERATIONS.get(tool, {""}):
            item = {
                "type": "mcp_tool_call",
                "server": "computer-use",
                "status": "completed",
                "tool": tool,
                "arguments": {"operation": operation, "surface": "browser"},
            }
            lines.append(json.dumps({"type": "item.completed", "item": item}))
    assert _cua_coverage.analyze_cua_transcript(lines).ok
    lines.append(json.dumps({"type": "item.started", "item": {"type": "command_execution"}}))
    report = _cua_coverage.analyze_cua_transcript(lines)
    assert not report.ok and report.transcript_violations == ["command_execution"]


@pytest.mark.parametrize(
    ("handler", "widget", "extra", "field", "expected"),
    [
        ("on_entry_changed", {"get_text": lambda: "smoke"}, (), "entry_text", "smoke"),
        ("on_entry_activate", {"get_text": lambda: "smoke"}, (), "submitted_text", "smoke"),
        (
            "on_semantic_checkbox_toggled",
            {"get_active": lambda: True},
            (),
            "checkbox_toggled",
            True,
        ),
        (
            "on_semantic_expander_expanded",
            {"get_expanded": lambda: True},
            (None,),
            "expander_expanded",
            True,
        ),
    ],
)
def test_pointer_fixture_saves_a_change_right_after_another_write(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    handler: str,
    widget: dict[str, Any],
    extra: tuple[object, ...],
    field: str,
    expected: object,
) -> None:
    # GTK is not installed in CI, and the handlers do not need a display.
    gtk = SimpleNamespace(Window=object)
    repository = SimpleNamespace(Gdk=MagicMock(), GLib=MagicMock(), Gtk=gtk)
    monkeypatch.setitem(sys.modules, "gi", MagicMock(repository=repository))
    monkeypatch.setitem(sys.modules, "gi.repository", repository)
    monkeypatch.delitem(sys.modules, "gtk_pointer_smoke_fixture", raising=False)
    fixture = importlib.import_module("gtk_pointer_smoke_fixture")
    monkeypatch.delitem(sys.modules, "gtk_pointer_smoke_fixture")
    monkeypatch.setattr(fixture, "time", SimpleNamespace(time=lambda: 100.0))
    window = object.__new__(fixture.PointerSmokeWindow)
    window.__dict__.update(state_path=tmp_path / "state.json", state={}, update_status=Mock())

    window.write_state()
    getattr(window, handler)(SimpleNamespace(**widget), *extra)

    saved = live_desktop_smoke.load_state(window.state_path)
    assert saved is not None
    assert saved[field] == expected
