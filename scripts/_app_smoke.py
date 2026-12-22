"""Launch one real app and drive it through MCP, for the live app smokes."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import time
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager
from pathlib import Path
from typing import Any

from live_desktop_smoke import (
    CLIENT,
    McpClient,
    appshot_action_fences,
    grouped_structured_result,
    isolated_daemon_env,
    require_no_portal_approval_pending,
    require_ok,
    wait_for_app_snapshot_result,
)

REPO_ROOT = Path(__file__).resolve().parents[1]
EDITOR_FILE = "proof.txt"


def failure(message: str, label: str, value: Any) -> RuntimeError:
    return RuntimeError(f"{message}\n{label}={json.dumps(value, indent=2, sort_keys=True)}")


def require_installed(binary: str) -> None:
    if shutil.which(binary) is None:
        raise RuntimeError(f"required binary is not installed: {binary}")


def stop_app(process: subprocess.Popen[str], name: str) -> None:
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    stderr = process.stderr.read() if process.stderr is not None else ""
    if stderr.strip():
        print(f"{name} stderr: {stderr.strip()}")


@contextmanager
def app_snapshot(
    name: str,
    command: Sequence[str],
    *,
    title: str,
    tools: set[str],
    workdir: Path,
    cwd: Path = REPO_ROOT,
    env: dict[str, str] | None = None,
) -> Iterator[tuple[McpClient, dict[str, Any]]]:
    """Yield a client of a private daemon and its snapshot of the app's window."""
    app = subprocess.Popen(
        command,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
        cwd=cwd,
        env={**os.environ, **(env or {})},
    )
    client = McpClient(
        [str(CLIENT), "mcp"],
        extra_env=isolated_daemon_env(
            {"SKY_CUA_SERVICE_SOCKET_PATH": str(workdir / "service.sock")}
        ),
    )
    try:
        client.initialize()
        missing = sorted(tools - {tool["name"] for tool in client.tools_list()})
        if missing:
            raise RuntimeError(f"MCP server did not advertise required tools: {missing}")

        result = wait_for_app_snapshot_result(client, title, deadline=time.time() + 30)
        if result.get("isError"):
            if (result.get("structuredContent") or {}).get("code") == "PortalApprovalPending":
                raise failure(
                    f"{name} smoke is still waiting on portal approval. "
                    "Approve the KDE dialog and re-run.",
                    "result",
                    result,
                )
            raise failure(f"{name} smoke failed before a snapshot was produced.", "result", result)
        snapshot = result["structuredContent"]
        require_no_portal_approval_pending(snapshot, f"{name} snapshot")
        yield client, snapshot
    finally:
        client.close()
        stop_app(app, name)


def largest(elements: Sequence[dict[str, Any]]) -> dict[str, Any]:
    return max(
        elements,
        key=lambda element: float(element["bounds"]["width"]) * float(element["bounds"]["height"]),
    )


def describe(element: dict[str, Any]) -> str:
    fields = {key: element.get(key) for key in ("element_index", "role", "name", "bounds")}
    return json.dumps(fields, sort_keys=True)


def require_title(name: str, focused_app: dict[str, Any], title: str, window: str) -> None:
    if title.lower() not in (focused_app.get("window_title") or "").lower():
        raise failure(
            f"{name} smoke did not focus the expected {window}.", "focused_app", focused_app
        )


def find_editor(name: str, snapshot: dict[str, Any]) -> dict[str, Any]:
    elements = snapshot.get("elements", [])
    candidates = [
        element
        for element in elements
        if element.get("role") == "text"
        and element.get("backend_ref")
        and element.get("bounds")
        and float(element["bounds"].get("width", 0) or 0) > 500
        and float(element["bounds"].get("height", 0) or 0) > 300
    ]
    if not candidates:
        raise failure(f"did not find a plausible {name} editor element.", "elements", elements)
    return largest(candidates)


def run_editor_smoke(
    name: str, command: Sequence[str], *, desktop_file_id: str | None = None
) -> int:
    """Replace the text of a file open in an XWayland editor, save it and read the file back.

    `set_value` must take the heuristics-backed physical replacement path.
    """
    binary = command[0]
    expected_text = f"hello from sky-cua {binary} proof\nsecond line\n"
    print(f"Starting live {name} smoke.")
    print("If KDE shows a portal approval prompt, approve it so the test can continue.\n")
    require_installed(binary)

    with tempfile.TemporaryDirectory(prefix=f"sky-cua-{binary}-smoke-") as tmpdir:
        workdir = Path(tmpdir)
        file_path = workdir / EDITOR_FILE
        file_path.write_text("old value\n", encoding="utf-8")
        with app_snapshot(
            name,
            [*command, str(file_path)],
            title=EDITOR_FILE,
            tools={"desktop_keyboard", "desktop_set_value", "list_resources", "observe"},
            workdir=workdir,
            env={"QT_QPA_PLATFORM": "xcb"},
        ) as (client, snapshot):
            editor = find_editor(name, snapshot)
            focused_app = snapshot.get("focused_app") or {}
            if desktop_file_id and focused_app.get("desktop_file_id") != desktop_file_id:
                raise failure(
                    f"{name} smoke did not focus the expected app.", "focused_app", focused_app
                )
            require_title(name, focused_app, EDITOR_FILE, "file window")

            set_value = client.tools_call(
                30,
                "desktop_set_value",
                {
                    **appshot_action_fences(snapshot),
                    "element_index": editor["element_index"],
                    "value": expected_text,
                },
            )
            require_ok(set_value, f"{name} set_value")
            diagnostics = grouped_structured_result(set_value).get("diagnostics") or []
            heuristic = next(
                (
                    entry
                    for entry in diagnostics
                    if entry.get("code") == "HeuristicSetValueFallbackUsed"
                ),
                None,
            )
            if heuristic is None:
                raise failure(
                    f"{name} set_value did not surface the heuristics-backed fallback diagnostic.",
                    "result",
                    set_value,
                )
            if "routing=prefer_physical_fallback" not in (heuristic.get("details") or ""):
                raise failure(
                    f"{name} set_value did not report the expected routing preference.",
                    "diagnostic",
                    heuristic,
                )

            save = client.tools_call(
                31,
                "desktop_keyboard",
                {"operation": "press_key", **appshot_action_fences(snapshot), "key": "Ctrl+S"},
            )
            require_ok(save, f"{name} save")
            saved = grouped_structured_result(save)
            if "x11 input fallback" not in (saved.get("message") or "").lower():
                raise failure(
                    f"{name} save did not route through the X11 keyboard fallback.", "result", save
                )

            final_text = wait_for_file(file_path, lambda text: text == expected_text)
            if final_text != expected_text:
                raise RuntimeError(
                    f"{name} smoke saved the wrong file contents.\n"
                    f"expected={expected_text!r}\n"
                    f"actual={final_text!r}"
                )

            print(f"Focused app: {focused_app}")
            print(f"Editor target: {describe(editor)}")
            print(f"set_value diagnostics: {json.dumps(diagnostics, sort_keys=True)}")
            print(f"save result: {json.dumps(saved, sort_keys=True)}")
            print(f"final file bytes: {final_text!r}")
            print(f"\nLive {name} smoke completed successfully.")
            return 0


def wait_for_file(path: Path, done: Callable[[str], bool]) -> str | None:
    """The file's text once it is done, or its last text after ten seconds."""
    deadline = time.time() + 10
    text = None
    while time.time() < deadline:
        if path.exists():
            text = path.read_text(encoding="utf-8")
            if done(text):
                break
        time.sleep(0.25)
    return text
