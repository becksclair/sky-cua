from __future__ import annotations

import os
import subprocess
import tempfile
from collections.abc import Iterable
from pathlib import Path
from typing import Any

from _codex_exec import plugin_mention
from live_desktop_smoke import find_editable, normalized_appshot, require_editable_readback

TITLE = "sky-cua text readback smoke"
INITIAL_VALUE = "stale-readback"
REPLACEMENT_VALUE = "verified-readback"


def run_zenity_readback_dialog() -> subprocess.Popen[str]:
    return subprocess.Popen(
        [
            "zenity",
            "--entry",
            f"--title={TITLE}",
            "--text=sky-cua text readback smoke",
            f"--entry-text={INITIAL_VALUE}",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=dict(os.environ),
    )


def readback_artifact_dir() -> Path:
    # Each client creates a temporary authenticated Codex home here.
    return Path(tempfile.mkdtemp(prefix="sky-cua-readback-"))


def text_readback_prompt(codex_home: Path) -> str:
    return f"""
Use {plugin_mention(codex_home)} and its bundled computer-use skill.
Use only the computer-use MCP server to inspect the visible zenity entry dialog titled `{TITLE}`, edit it and submit it. Return only the schema result.

Required workflow:
- Find the dialog with `list_resources(surface="desktop", resource="windows")`.
- Call `observe(surface="desktop", window_title="{TITLE}")`. Verify the editable element's `value` and `text.content` both equal `{INITIAL_VALUE}`.
- Call `desktop_set_value` on its element_index with value `{REPLACEMENT_VALUE}`.
- Repeat the same `observe` until a fresh AppShot shows `{REPLACEMENT_VALUE}` in both fields.
- Submit with `desktop_pointer` using operation `click` on the updated OK button's element_index.
- Each action requires the appshot_id and action_snapshot.snapshot_id from the observation that supplied the element_index.

Rules:
- Do not use shell commands, process inspection, OCR-only proof, xdotool, wmctrl, or clipboard tricks to read or change the entry.
- If blocked by portal approval or missing app state, classify the result honestly instead of inventing success.
- Set `initial_value` to the value observed from snapshot readback and `replacement_value` to the value observed from the fresh post-edit snapshot.
""".strip()


def require_submitted_value(dialog: subprocess.Popen[str], artifact_dir: Path) -> None:
    if dialog.poll() is None:
        dialog.terminate()
        try:
            dialog.wait(timeout=5)
        except subprocess.TimeoutExpired:
            dialog.kill()
        raise SystemExit(f"text readback smoke did not submit the dialog; inspect {artifact_dir}")
    stdout, stderr = dialog.communicate(timeout=5)
    if dialog.returncode != 0:
        raise SystemExit(
            f"zenity text readback dialog exited with {dialog.returncode}; "
            f"stdout={stdout!r} stderr={stderr!r}; inspect {artifact_dir}"
        )
    if stdout.strip() != REPLACEMENT_VALUE:
        raise SystemExit(
            f"expected submitted value {REPLACEMENT_VALUE!r}, got {stdout.strip()!r}; "
            f"inspect {artifact_dir}"
        )


def close_dialog_if_running(dialog: subprocess.Popen[str]) -> None:
    if dialog.poll() is None:
        dialog.terminate()
        try:
            dialog.wait(timeout=2)
        except subprocess.TimeoutExpired:
            dialog.kill()


def require_text_readback_message(message: dict[str, Any], artifact_dir: Path) -> None:
    if message.get("status") != "completed":
        raise SystemExit(
            f"text readback smoke returned non-completed status: {message}; inspect {artifact_dir}"
        )
    if message.get("initial_value") != INITIAL_VALUE:
        raise SystemExit(
            f"text readback smoke did not report initial value from readback: {message}; "
            f"inspect {artifact_dir}"
        )
    if message.get("replacement_value") != REPLACEMENT_VALUE:
        raise SystemExit(
            f"text readback smoke did not report replacement value from readback: {message}; "
            f"inspect {artifact_dir}"
        )


def require_transcript_readback_values(items: Iterable[dict[str, Any]], artifact_dir: Path) -> None:
    initial_shot = None
    for item in items:
        if (
            item.get("server") != "computer-use"
            or item.get("tool") != "observe"
            or item.get("status") != "completed"
            or item.get("error")
            or (item.get("arguments") or {}).get("window_title") != TITLE
        ):
            continue
        result = item.get("result") or {}
        if result.get("isError") or result.get("is_error"):
            continue
        # The app-server and exec transcripts use different casing.
        content = result.get("structuredContent") or result.get("structured_content") or {}
        if content.get("tool") != "observe" or content.get("branch") != "desktop":
            continue
        snapshot = normalized_appshot(content.get("result") or {})
        shot = snapshot.get("appshot_id")
        if not isinstance(shot, str) or not shot or not snapshot.get("elements"):
            continue
        try:
            require_editable_readback(
                find_editable(snapshot),
                INITIAL_VALUE if initial_shot is None else REPLACEMENT_VALUE,
                snapshot=snapshot,
                label="zenity",
            )
        except RuntimeError:
            # Partial or still-stale observations may precede the update.
            continue
        if initial_shot is None:
            initial_shot = shot
        elif shot != initial_shot:
            return

    raise RuntimeError(
        f"Expected initial and then updated editable readback in distinct desktop "
        f"observations. Inspect {artifact_dir}"
    )
