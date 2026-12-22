#!/usr/bin/env python3
"""Operator-run native Wayland Ghostty workflow smoke.

This launches Ghostty as a real GTK/Wayland app, targets it through MCP, and
proves keyboard-driven control by creating project-summary artifacts on disk.
The important detail is that keyboard actions stay element-scoped so the
backend can use AT-SPI focus; Ghostty's reported AT-SPI extents are not
trustworthy enough for a pre-click driven by physical coordinates.
"""

from __future__ import annotations

import json
import tempfile
from pathlib import Path
from typing import Any

from _app_smoke import (
    app_snapshot,
    describe,
    failure,
    largest,
    require_installed,
    require_title,
    wait_for_file,
)
from live_desktop_smoke import (
    McpClient,
    appshot_action_fences,
    grouped_structured_result,
    require_ok,
)

GHOSTTY_TITLE = "sky-cua ghostty smoke"
SUMMARY_NAME = "project-summary.md"
COUNT_NAME = "project-summary.lines"
EXPECTED_TEXT = (
    "# sky-cua\n"
    "\n"
    "- Rust-native split client/service Codex Computer Use plugin.\n"
    "- Wayland-first capture, input, and AT-SPI semantics on Linux.\n"
    "- Live-proven KDE Wayland, X11 fallback, and app-specific smoke workflows.\n"
)
SUMMARY_COMMAND = (
    "printf '%s\\n' '# sky-cua' '' "
    "'- Rust-native split client/service Codex Computer Use plugin.' "
    "'- Wayland-first capture, input, and AT-SPI semantics on Linux.' "
    "'- Live-proven KDE Wayland, X11 fallback, and app-specific smoke workflows.' "
    f"> {SUMMARY_NAME}"
)
COUNT_COMMAND = f"wc -l {SUMMARY_NAME} > {COUNT_NAME}"


def find_ghostty_target(snapshot: dict[str, Any]) -> dict[str, Any]:
    title_lower = GHOSTTY_TITLE.lower()
    candidates = [
        element
        for element in snapshot.get("elements", [])
        if element.get("backend_ref")
        and element.get("bounds")
        and "focus" in (element.get("semantic_actions") or [])
    ]
    named_widget = next(
        (
            element
            for element in candidates
            if element.get("role") == "widget"
            and title_lower in ((element.get("name") or "").lower())
        ),
        None,
    )
    if named_widget is not None:
        return named_widget

    if not candidates:
        raise failure(
            "did not find a plausible Ghostty focus target.",
            "elements",
            snapshot.get("elements", []),
        )
    return largest(candidates)


def run_command(
    client: McpClient, snapshot: dict[str, Any], first_id: int, label: str, command: str
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Type a shell command and press Enter."""
    results = []
    for offset, (operation, argument, step) in enumerate(
        (("type_text", {"text": command}, "type_text"), ("press_key", {"key": "Enter"}, "enter"))
    ):
        result = client.tools_call(
            first_id + offset,
            "desktop_keyboard",
            {"operation": operation, **appshot_action_fences(snapshot), **argument},
        )
        require_ok(result, f"Ghostty {label} {step}")
        results.append(grouped_structured_result(result))
    return results[0], results[1]


def main() -> int:
    print("Starting live Ghostty Wayland smoke.")
    print("If KDE shows a portal approval prompt, approve it so the test can continue.\n")
    require_installed("ghostty")

    with tempfile.TemporaryDirectory(prefix="sky-cua-ghostty-smoke-") as tmpdir:
        workdir = Path(tmpdir)
        count_path = workdir / COUNT_NAME
        with app_snapshot(
            "Ghostty",
            ["ghostty", f"--title={GHOSTTY_TITLE}", "-e", "bash", "--noprofile", "--norc"],
            title=GHOSTTY_TITLE,
            tools={"desktop_keyboard", "list_resources", "observe"},
            workdir=workdir,
            cwd=workdir,
        ) as (client, snapshot):
            focused_app = snapshot.get("focused_app") or {}
            if focused_app.get("desktop_file_id") != "com.mitchellh.ghostty.desktop":
                raise failure(
                    "Ghostty smoke did not focus the expected desktop app.",
                    "focused_app",
                    focused_app,
                )
            if str(focused_app.get("app_id") or "").startswith("x11:"):
                raise failure(
                    "Ghostty smoke surfaced as X11/XWayland instead of native Wayland.",
                    "focused_app",
                    focused_app,
                )
            require_title("Ghostty", focused_app, GHOSTTY_TITLE, "titled window")
            target = find_ghostty_target(snapshot)

            typed, entered = run_command(client, snapshot, 30, "summary", SUMMARY_COMMAND)
            final_text = wait_for_file(workdir / SUMMARY_NAME, lambda text: text == EXPECTED_TEXT)
            if final_text != EXPECTED_TEXT:
                raise RuntimeError(
                    "Ghostty smoke wrote the wrong summary bytes.\n"
                    f"expected={EXPECTED_TEXT!r}\n"
                    f"actual={final_text!r}"
                )

            run_command(client, snapshot, 32, "count", COUNT_COMMAND)
            count_text = wait_for_file(count_path, lambda text: SUMMARY_NAME in text)
            if count_text is None:
                raise RuntimeError(
                    f"Ghostty smoke did not produce the line-count artifact.\npath={count_path}"
                )
            if not count_text.strip().startswith("5 "):
                raise RuntimeError(
                    f"Ghostty smoke produced an unexpected line count.\nactual={count_text!r}"
                )

            print(f"Focused app: {focused_app}")
            print(f"Target element: {describe(target)}")
            print(f"type_text result: {json.dumps(typed, sort_keys=True)}")
            print(f"press_key result: {json.dumps(entered, sort_keys=True)}")
            print(f"summary bytes: {final_text!r}")
            print(f"count file: {count_text!r}")
            print("\nLive Ghostty Wayland smoke completed successfully.")
            return 0


if __name__ == "__main__":
    raise SystemExit(main())
