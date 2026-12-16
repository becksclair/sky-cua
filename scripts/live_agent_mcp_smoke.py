#!/usr/bin/env python3
"""Generic agent MCP smoke harness for sky-cua.

Supports OpenCode and Pi. Claude Code has no approved model route, so it is
reported as blocked before any prompt.
Usage:
  python3 scripts/live_agent_mcp_smoke.py --agent pi --mode route
  python3 scripts/live_agent_mcp_smoke.py --agent opencode --mode wiring
  python3 scripts/live_agent_mcp_smoke.py --agent pi --mode dialog --fixture kdialog
"""

from __future__ import annotations

import argparse
import contextlib
import json
import subprocess
import sys
import time
from collections import deque
from pathlib import Path
from typing import Any

from _agent_mcp_smoke import (
    dismissed_json_from_text,
    make_artifact_dir,
    prepare_route,
    run_agent,
    write_blocked_result,
    write_result,
)
from _model_profiles import ModelPolicyError

FIXTURES: dict[str, dict[str, Any]] = {
    "zenity": {
        "argv": [
            "zenity",
            "--info",
            "--title",
            "sky-cua agent smoke",
            "--text",
            "Agent sky-cua smoke dialog",
            "--width",
            "360",
        ],
        "title": "sky-cua agent smoke",
        "prompt_suffix": "dismiss it by confirming OK",
    },
    "kdialog": {
        "argv": [
            "kdialog",
            "--title",
            "sky-cua agent smoke",
            "--msgbox",
            "Agent sky-cua smoke dialog",
        ],
        "title": "sky-cua agent smoke",
        "prompt_suffix": "dismiss it by confirming OK",
    },
}
PI_MCP_GUIDANCE = (
    "The sky-cua tools are named mcp__sky_cua__<tool>. Prefer mcp__sky_cua__observe with "
    '{"surface":"desktop","element_query":"<title>"}, then mcp__sky_cua__desktop_keyboard with '
    '{"operation":"press_key","key":"Enter"}. '
    "Do not call desktop list_resources with title_contains; desktop windows do not support "
    "that filter."
)
SKY_CUA_ACTION_TOOL_NAMES = {
    "activate_window",
    "browser_claim_tab",
    "browser_input",
    "browser_navigate",
    "browser_open",
    "browser_scroll",
    "desktop_action",
    "desktop_keyboard",
    "desktop_pointer",
    "desktop_scroll",
    "desktop_semantic",
    "desktop_set_value",
    "desktop_toggle",
    "phone_app_action",
    "phone_app_force_stop",
    "phone_app_install",
    "phone_connection",
    "phone_keyboard",
    "phone_notification_action",
    "phone_notification_reply",
    "phone_pair_wireless",
    "phone_pointer",
    "phone_setup",
    "desktop_launch_app",
}


def build_agent_prompt(*, agent: str, fixture_title: str, prompt_suffix: str) -> str:
    prompt = (
        "Read and follow the installed computer-use skill available in this host. "
        f"Use the sky-cua MCP tools (server name sky_cua, sky-cua, or computer-use). "
        f"Find the dialog titled '{fixture_title}' and {prompt_suffix}. "
        f"Keep the interaction simple and direct; use window/state/click/keyboard tools only as needed. "
        f"For a focused confirmation dialog, desktop_keyboard Enter is acceptable. "
        f"Do not use shell commands, process inspection, OCR, window-manager commands, "
        f"global keyboard shortcuts, or non-sky-cua desktop shortcuts as substitutes for sky-cua MCP tools. "
    )
    if agent == "pi":
        prompt += PI_MCP_GUIDANCE + " "
    prompt += (
        "After a successful sky-cua action, return immediately without extra verification loops. "
        "Return a JSON object with keys: dialog_text (string or null), dismissed (boolean)."
    )
    return prompt


def _parse_dismissed_from_stdout(stdout_path: Path) -> bool | None:
    """Scan the agent's stdout for a JSON object with a 'dismissed' key."""
    if not stdout_path.exists():
        return None
    latest: bool | None = None
    tail: deque[str] = deque(maxlen=512)
    with stdout_path.open(encoding="utf-8") as stdout_file:
        for line in stdout_file:
            tail.append(line)
            parsed = _dismissed_from_stdout_line(line)
            if parsed is not None:
                latest = parsed
    if latest is not None:
        return latest
    return dismissed_json_from_text("".join(tail))


def _dismissed_from_stdout_line(line: str) -> bool | None:
    try:
        event = json.loads(line)
    except json.JSONDecodeError:
        return dismissed_json_from_text(line)
    if isinstance(event, dict):
        latest: bool | None = None
        for payload in _assistant_text_payloads_from_event(event):
            parsed = dismissed_json_from_text(payload)
            if parsed is not None:
                latest = parsed
        if latest is not None:
            return latest
    return dismissed_json_from_text(line)


def _assistant_text_payloads_from_event(event: dict[str, object]) -> list[str]:
    part = event.get("part")
    if event.get("type") == "text" and isinstance(part, dict) and part.get("type") == "text":
        text = part.get("text")
        if isinstance(text, str):
            return [text]
    message = event.get("message")
    if not isinstance(message, dict) or message.get("role") != "assistant":
        return []
    payloads: list[str] = []
    content = message.get("content")
    if isinstance(content, list):
        for item in content:
            if isinstance(item, dict) and item.get("type") == "text":
                text = item.get("text")
                if isinstance(text, str):
                    payloads.append(text)
    return payloads


def report_blocked(artifact_dir: Path, agent: str, reason: ModelPolicyError) -> int:
    result = write_blocked_result(artifact_dir, agent, str(reason))
    print(json.dumps(result, indent=2), file=sys.stderr)
    return 1


def run_route_check(*, agent: str, model: str | None = None) -> int:
    """Check the model route without inference, a fixture or a tool call."""
    try:
        route = prepare_route(agent, model)
    except ModelPolicyError as exc:
        print(json.dumps({"agent": agent, "blocked": str(exc), "ok": False}), file=sys.stderr)
        return 1
    print(json.dumps({"agent": agent, "route": route.model, "ok": True}))
    return 0


def run_fixture_smoke(
    *,
    agent: str,
    fixture_name: str,
    model: str | None = None,
    profile_name: str | None = None,
) -> int:
    fixture = FIXTURES[fixture_name]
    smoke_name = profile_name or fixture_name
    artifact_dir = make_artifact_dir(agent, smoke_name)
    try:
        route = prepare_route(agent, model)
    except ModelPolicyError as exc:
        return report_blocked(artifact_dir, agent, exc)

    dialog = subprocess.Popen(fixture["argv"])

    try:
        prompt = build_agent_prompt(
            agent=agent,
            fixture_title=fixture["title"],
            prompt_suffix=fixture["prompt_suffix"],
        )

        proc = run_agent(agent, prompt, artifact_dir, route=route)

        # Parse the agent's stdout for a JSON result with a "dismissed" field.
        # The observed fixture state is the acceptance signal; the self-report
        # is retained as diagnostic evidence because small models can dismiss a
        # dialog with a real tool action and still summarize it poorly.
        stdout_path = artifact_dir / f"{agent}.stdout.log"
        agent_dismissed = _parse_dismissed_from_stdout(stdout_path)
        tool_evidence = any(call.succeeded for call in proc.tool_calls)
        action_tool_evidence = any(
            call.succeeded and call.tool in SKY_CUA_ACTION_TOOL_NAMES for call in proc.tool_calls
        )

        time.sleep(1)
        dialog_alive = dialog.poll() is None
        dialog_dismissed = not dialog_alive

        ok = proc.returncode == 0 and dialog_dismissed and action_tool_evidence

        result = write_result(
            artifact_dir,
            agent,
            proc,
            dialog_alive,
            extra={
                "agent_dismissed": agent_dismissed,
                "dialog_dismissed": dialog_dismissed,
                "fixture": fixture_name,
                "ok": ok,
                "action_tool_evidence": action_tool_evidence,
                "tool_evidence": tool_evidence,
            },
        )

        if not result["ok"]:
            print(
                f"{agent} {smoke_name} smoke FAILED: {artifact_dir}",
                file=sys.stderr,
            )
            print(json.dumps(result, indent=2), file=sys.stderr)
            return 1

        print(f"{agent} {smoke_name} smoke passed: {artifact_dir}")
        print(json.dumps(result, indent=2))
        return 0

    finally:
        if dialog.poll() is None:
            dialog.terminate()
            try:
                dialog.wait(timeout=2)
            except subprocess.TimeoutExpired:
                dialog.kill()
                with contextlib.suppress(subprocess.TimeoutExpired):
                    dialog.wait(timeout=5)


WIRING_TOOL_NAMES = {"doctor", "observe"}
PI_WIRING_GUIDANCE = (
    "The sky-cua tools are named mcp__sky_cua__<tool>. Use mcp__sky_cua__doctor with {} or "
    'mcp__sky_cua__observe with {"surface":"desktop"}.'
)


def build_wiring_prompt(agent: str) -> str:
    """Prompt for the minimal MCP wiring check: list tools, call one read-only tool."""
    prompt = (
        "Use the sky-cua MCP tools (server name sky_cua, sky-cua, or computer-use). "
        "This is a wiring check, not a task: confirm the sky-cua tool schema is available to you, "
        "then call exactly ONE read-only sky-cua tool to prove the connection works. "
        'Prefer `doctor` (no arguments) or `observe` with {"surface":"desktop"}. '
        "Do not perform any input actions (no clicks, typing, key presses, or scrolling) and do not "
        "use shell commands, process inspection, or non-sky-cua tools. "
    )
    if agent == "pi":
        prompt += PI_WIRING_GUIDANCE + " "
    prompt += (
        "After the read-only tool returns, stop and return a JSON object with keys: "
        "tools_listed (boolean: whether the sky-cua tool schema was visible), "
        "read_only_tool_called (string: the tool name you called), "
        "error (string or null: any error you observed)."
    )
    return prompt


def run_wiring_check(*, agent: str, model: str | None = None) -> int:
    """Minimal MCP smoke: prove the agent sees the sky-cua schema and a read-only call succeeds.

    This replaces the dialog-dismiss task for opencode/pi in the consolidated matrix. It proves
    only that MCP is wired for the agent: the schema loads and one read-only tool (doctor/observe)
    returns without error. Substantive tool-use coverage lives in the codex CUA smoke.
    """
    artifact_dir = make_artifact_dir(agent, "wiring")
    try:
        route = prepare_route(agent, model)
    except ModelPolicyError as exc:
        return report_blocked(artifact_dir, agent, exc)

    prompt = build_wiring_prompt(agent)
    proc = run_agent(agent, prompt, artifact_dir, route=route)

    # A successful read-only sky-cua tool call is the acceptance signal: the schema loaded and a
    # tool returned without error. Attempting an input action fails the check.
    tool_evidence = any(
        call.succeeded and call.tool in WIRING_TOOL_NAMES for call in proc.tool_calls
    ) and not any(call.tool in SKY_CUA_ACTION_TOOL_NAMES for call in proc.tool_calls)
    ok = proc.returncode == 0 and tool_evidence

    result = write_result(
        artifact_dir,
        agent,
        proc,
        dialog_alive=False,
        extra={
            "mode": "wiring",
            "ok": ok,
            "tool_evidence": tool_evidence,
        },
    )

    if not result["ok"]:
        print(f"{agent} wiring smoke FAILED: {artifact_dir}", file=sys.stderr)
        print(json.dumps(result, indent=2), file=sys.stderr)
        return 1

    print(f"{agent} wiring smoke passed: {artifact_dir}")
    print(json.dumps(result, indent=2))
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Generic agent MCP smoke harness.")
    parser.add_argument(
        "--agent",
        choices=("opencode", "pi", "claude"),
        required=True,
        help="Agent to use for driving sky-cua.",
    )
    parser.add_argument(
        "--mode",
        choices=("route", "wiring", "dialog"),
        default="wiring",
        help=(
            "route: check the host's model, login and provider without inference. "
            "wiring (default): minimal schema + one read-only tool call. "
            "dialog: legacy find-and-dismiss-a-dialog task against --fixture."
        ),
    )
    parser.add_argument(
        "--fixture",
        choices=tuple(FIXTURES.keys()),
        default="zenity",
        help="Desktop fixture to launch (dialog mode only).",
    )
    parser.add_argument(
        "--model",
        default=None,
        help="Accepted only when it names the approved model for this host.",
    )
    args = parser.parse_args()
    if args.mode == "route":
        return run_route_check(agent=args.agent, model=args.model)
    if args.mode == "wiring":
        return run_wiring_check(agent=args.agent, model=args.model)
    return run_fixture_smoke(agent=args.agent, fixture_name=args.fixture, model=args.model)


if __name__ == "__main__":
    raise SystemExit(main())
