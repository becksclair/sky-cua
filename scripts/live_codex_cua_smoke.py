#!/usr/bin/env python3
"""Single-run codex CUA smoke: exercise every computer-use + browser-use tool.

This is the substantive codex-CLI gate. In one ``codex exec`` run the agent must
drive the full sky-cua tool surface against live fixtures:

- desktop (GTK pointer fixture): click, secondary-click, drag, scroll, type,
  editable readback, a checkbox toggle, an expander, window
  activation, and desktop observation/screenshots; and
- browser (a new tab on the VM's paired Browse profile): open and navigate a tab,
  click, type, press a key, scroll, observe the page, and
  screenshot it — including reading a pixels-only token rendered on a page <canvas>
  (the model-image vision proof folded in from the retired WebP readback smoke).

After the run a deterministic gate proves, from the transcript, that every
required tool/operation was called with no unrecovered tool errors (a transient
error followed by a successful retry of the same operation is recovery, not
failure), cross-checked against the fixtures' ground truth. The qualitative host
judge (live_agent_perf_judge.py)
runs separately on the host over the artifacts this smoke writes.
"""

from __future__ import annotations

import argparse
import base64
import http.server
import io
import json
import os
import secrets
import subprocess
import threading
import time
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import Any, cast

from PIL import Image, ImageDraw, ImageFont

from _artifact_helpers import sha256_file, write_json_durably
from _codex_exec import (
    DESKTOP_E2E_EXEC_ARGS,
    make_artifact_dir,
    plugin_mention,
    prepare_chatgpt_plugin_test_home,
    read_last_message,
    run_codex_exec,
)
from _cua_coverage import analyze_cua_transcript, judge_input_digests
from _model_profiles import TERRA_MODEL, ModelPolicyError, required_reasoning_effort, resolve_model
from _plugin_bundle import (
    REPO_ROOT,
    current_runtime_platform,
    installed_plugin_root,
    runtime_binary_path,
    upsert_toml_key,
)
from deploy_freshness import read_build_stamp
from live_desktop_smoke import load_state, run_pointer_fixture, wait_for_stable_pointer_fixture

RESULT_SCHEMA = REPO_ROOT / "scripts" / "schemas" / "cua_full_smoke_result.json"
# This profile remains separately named even when it matches codex_exec, so the
# YAML states which model each harness owns.
DEFAULT_CUA_REASONING_EFFORT = required_reasoning_effort("codex_cua")


def _html_fixture_handler(
    body: bytes, evidence: dict[str, str]
) -> type[http.server.BaseHTTPRequestHandler]:
    class _Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            if self.path not in {"/marker", "/scroll"}:
                self.send_error(404)
                return
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 256:
                self.send_error(400)
                return
            evidence[self.path] = self.rfile.read(size).decode()
            self.send_response(204)
            self.end_headers()

        def do_GET(self) -> None:
            if self.path != "/cua.html":
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *_args: object) -> None:
            del format, _args
            return

    return _Handler


@contextmanager
def serve_html_fixture(html: bytes, evidence: dict[str, str]) -> Iterator[str]:
    """Serve a single static HTML page on a loopback port; yield its URL."""
    handler = _html_fixture_handler(html, evidence)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(
        target=server.serve_forever,
        kwargs={"poll_interval": 0.01},
        name="sky-cua-html-fixture",
        daemon=True,
    )
    thread.start()
    try:
        host, port = cast(tuple[str, int], server.server_address)
        yield f"http://{host}:{port}/cua.html"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def require_real_wayland_session() -> None:
    runtime_dir = os.environ.get("XDG_RUNTIME_DIR")
    wayland_display = os.environ.get("WAYLAND_DISPLAY")
    if not runtime_dir or not wayland_display:
        raise SystemExit(
            "codex CUA smoke requires a real Wayland session (XDG_RUNTIME_DIR + WAYLAND_DISPLAY)"
        )
    socket_path = Path(runtime_dir) / wayland_display
    if not socket_path.is_socket():
        raise SystemExit(f"Wayland session socket not found: {socket_path}")


def token_canvas(token: str) -> Image.Image:
    # Render server-side so even page source contains no textual answer.
    pixels = Image.new("RGB", (640, 160), "white")
    draw = ImageDraw.Draw(pixels)
    draw.rectangle((0, 0, 639, 159), outline="magenta", width=10)
    draw.text((25, 32), token, fill="black", font=ImageFont.load_default(size=76))
    return pixels


def browser_fixture_html(pixels: Image.Image) -> bytes:
    buffer = io.BytesIO()
    pixels.save(buffer, format="PNG")
    encoded = base64.b64encode(buffer.getvalue()).decode("ascii")
    return (
        "<!doctype html><html><head><meta charset='utf-8'>"
        "<title>sky-cua browser fixture</title></head>"
        "<body style='font-family:sans-serif;margin:24px'>"
        "<h1>sky-cua browser fixture</h1>"
        "<input id='field' placeholder='type here' style='font-size:20px'>"
        "<button id='submit' style='font-size:20px'>Submit</button>"
        "<div id='marker' style='font-size:24px;font-weight:bold'></div>"
        "<div style='height:100vh'>Scroll to see the canvas</div>"
        "<canvas id='token' width='640' height='160'></canvas>"
        "<script>"
        "const report=(path,body)=>fetch(path,{method:'POST',body});"
        "window.addEventListener('scroll',()=>{if(scrollY>0)report('/scroll','yes');});"
        "var submit=function(){"
        "const marker=document.getElementById('marker');"
        "marker.textContent=document.getElementById('field').value;"
        "report('/marker',marker.textContent);};"
        "document.getElementById('submit').addEventListener('click',submit);"
        "document.getElementById('field').addEventListener('keydown',function(e){"
        "if(e.key==='Enter'){submit();}});"
        "var ctx=document.getElementById('token').getContext('2d');"
        "const image=new Image();image.onload=()=>ctx.drawImage(image,0,0);"
        f"image.src='data:image/png;base64,{encoded}';"
        "</script></body></html>"
    ).encode()


def build_prompt(
    *,
    window_title: str,
    fixture_url: str,
    entry_sentinel: str,
    browser_sentinel: str,
) -> str:
    return f"""
Use the VM's paired OpenCode Browse profile and the desktop test window. Re-observe after each meaningful action. Only interact with the new fixture tab.

Phase B — browser tools
B1. Check status(component="browser") for the configured Browse profile. Use browser_open to create an owned tab. Use browser_navigate on that tab_id to visit {fixture_url}.
B2. List browser tabs to verify the new tab is present. It is already owned. Do not claim it or touch other tabs.
B3. `observe(surface="browser", tab_id=...)` and `capture_screen(surface="browser", tab_id=...)` on that tab.
B4. `browser_input(operation="click")` the text input, `browser_input(operation="type_text")` exactly `{browser_sentinel}`, and `browser_input(operation="press_key")` Enter so the page copies your text into the marker.
B5. Use `browser_scroll` with delta_y and no coordinates to scroll the viewport until the full magenta-bordered canvas is visible. Use capture_screen(surface="browser", tab_id=...) again on the same tab after scrolling.
B6. Read the high-contrast token rendered on the page <canvas> (format `CUA-XXXXXX`) from the browser screenshot image — it is pixels only and is NOT in the page text or DOM.

Phase C — desktop tools (the GTK window titled "{window_title}"):
C1. `activate_window` that window, then `capture_desktop` + `observe(surface="desktop")`.
C2. Click the "Physical click target" button (desktop_pointer click).
C3. Right-click the "Secondary-click region" (desktop_pointer secondary_click).
C4. Drag inside the "Drag region" from one side to the other (desktop_pointer drag).
C5. Scroll the "Scroll region" downward (desktop_scroll).
C6. Focus the text entry and type `draft` with `desktop_keyboard type_text`. Observe the entry, then replace its contents with exactly `{entry_sentinel}` using `desktop_set_value`. Confirm via a fresh observe readback.
C7. Press a key in the entry (desktop_keyboard press_key, e.g. End).
C8. Toggle the "Enable smoke option" check button (desktop_toggle).
C9. Expand the "Smoke details" expander (desktop_semantic expand).
C10. Activate the "Physical click target" button via desktop_action (activate or perform_action).
C11. Drag the horizontal slider's thumb to the right with a physical `desktop_pointer` drag (pass `duration_ms` ~600). The thumb starts at the far left (value 0); aim the drag start at the thumb itself and drag to about the right third so the value rises well above the middle. Re-observe to confirm the slider value increased.
C12. Drag-and-drop the "DnD source" chip onto the "Drop zone": a physical `desktop_pointer` drag from the chip to the drop zone (pass `duration_ms` ~600). Re-observe/capture to confirm the drop registered.

Rules:
- Use only sky-cua MCP tools. Use only inline images. Do not use shell commands, OCR utilities, xdotool/wmctrl, file reads, view_image, script evaluation, or page-source inspection to obtain values; read the entry/marker via tool readback and the canvas token from the screenshot image.
- Desktop and browser coordinate spaces are unrelated; never reuse coordinates across them.

Return the schema result:
- desktop_entry_text: the entry value you proved via desktop readback (should be `{entry_sentinel}`).
- browser_input_text: the text you typed into the browser field (should be `{browser_sentinel}`).
- browser_marker_text: the page marker value after submit.
- vision_token: the exact token read from the canvas image, including the `CUA-` prefix.
- status: `completed` only if every step succeeded, and the token was read from the screenshot; otherwise `blocked`.
""".strip()


def _ground_truth(
    *,
    browser_evidence: dict[str, str],
    state: dict[str, Any],
    message: dict[str, Any],
    token: str,
    entry_sentinel: str,
    browser_sentinel: str,
) -> dict[str, bool]:
    checks = {
        "completed": message.get("status") == "completed",
        "clicked": bool(state.get("clicked")),
        "secondary_clicked": bool(state.get("secondary_clicked")),
        "drag_completed": bool(state.get("drag_completed")),
        # >= 40 proves a real thumb-tracking drag (a teleport without a grab
        # leaves the value near 0) while giving the agent margin on exactly how
        # far right it drags.
        "slider_dragged": float(state.get("slider_h_value", 0.0) or 0.0) >= 40.0,
        "dnd_dropped": bool(state.get("dnd_dropped")),
        "scrolled": int(state.get("scroll_events", 0) or 0) > 0,
        "checkbox_toggled": bool(state.get("checkbox_toggled")),
        "expander_expanded": bool(state.get("expander_expanded")),
        "entry_sentinel_present": state.get("entry_text") == entry_sentinel
        and message.get("desktop_entry_text") == entry_sentinel,
        "browser_input_matches": message.get("browser_input_text") == browser_sentinel,
        "browser_marker_matches": browser_evidence.get("/marker") == browser_sentinel
        and message.get("browser_marker_text") == browser_sentinel,
        "browser_scrolled": browser_evidence.get("/scroll") == "yes",
        "vision_token_matches": message.get("vision_token") == token,
    }
    return checks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--plugin-bundle", type=Path, help="Use a complete development bundle staged by the host."
    )
    parser.add_argument("--symlink", action="store_true", help="Symlink the built bundle.")
    parser.add_argument(
        "--model",
        default=None,
        help=f"Require the configured Codex model ({TERRA_MODEL}).",
    )
    parser.add_argument("--reasoning-effort", default=None, help="Override codex reasoning effort.")
    parser.add_argument("--run-id", help="Host correlation ID for this judged run.")
    args = parser.parse_args()

    try:
        model = resolve_model("codex", args.model)
    except ModelPolicyError as exc:
        parser.error(str(exc))
    if "SKY_CUA_MODEL_SUPPORTS_IMAGES" in os.environ:
        parser.error("automatic vision proof requires SKY_CUA_MODEL_SUPPORTS_IMAGES unset")
    require_real_wayland_session()

    token = "CUA-" + secrets.token_hex(3).upper()
    entry_sentinel = "cua-entry-" + secrets.token_hex(2)
    browser_sentinel = "cua-browser-" + secrets.token_hex(2)
    artifact_dir = make_artifact_dir("codex-cua")
    if any(artifact_dir.iterdir()):
        raise SystemExit("codex CUA smoke requires a fresh artifact directory")

    coverage_summary: dict[str, Any] = {"ok": False, "stage": "setup"}
    result_exit = 1
    try:
        with ExitStack() as stack:
            # Desktop fixture.
            state_path = artifact_dir / "pointer-state.json"
            fixture = run_pointer_fixture(state_path)
            stack.callback(_terminate_process, fixture)
            fixture_state = wait_for_stable_pointer_fixture(state_path, deadline=time.time() + 40)
            window_title = str(fixture_state.get("title") or "sky-cua live pointer smoke")

            browser_evidence: dict[str, str] = {}
            canvas = token_canvas(token)
            fixture_url = stack.enter_context(
                serve_html_fixture(browser_fixture_html(canvas), browser_evidence)
            )
            codex_home = prepare_chatgpt_plugin_test_home(
                artifact_dir=artifact_dir, symlink=args.symlink, plugin_bundle=args.plugin_bundle
            )
            # Older CLI traces can omit file-based image reads. Disable
            # both shortcuts in this run's disposable home before launch.
            config = codex_home / "config.toml"
            settings = upsert_toml_key(config.read_text(), "features", "shell_tool", "false")
            config.write_text(upsert_toml_key(settings, "features", "view_image", "false"))
            client = installed_plugin_root(codex_home) / runtime_binary_path(
                current_runtime_platform(), "sky-cua-client"
            )
            stamp = read_build_stamp(client) or {}
            installed = {
                "git_sha": stamp.get("git_sha"),
                "source_fingerprint": stamp.get("source_fingerprint"),
                "client_sha256": sha256_file(client),
                "symlink": args.symlink,
            }
            plugin_surface = plugin_mention(codex_home)
            print(f"codex CUA smoke plugin surface: {plugin_surface}", flush=True)
            prompt = f"Use {plugin_surface} and its bundled computer-use skill.\n" + build_prompt(
                window_title=window_title,
                fixture_url=fixture_url,
                entry_sentinel=entry_sentinel,
                browser_sentinel=browser_sentinel,
            )
            result = run_codex_exec(
                prompt=prompt,
                artifact_dir=artifact_dir,
                output_schema=RESULT_SCHEMA,
                model=model,
                reasoning_effort=args.reasoning_effort or DEFAULT_CUA_REASONING_EFFORT,
                extra_env={"CODEX_HOME": str(codex_home), "SKY_CUA_BROWSER_CONTROL_MODE": "browse"},
                extra_args=DESKTOP_E2E_EXEC_ARGS,
            )
            result_exit = result.exit_code

            # Deterministic gate: coverage + no unrecovered tool errors, from the
            # transcript (recovered retries stay informational, not fatal).
            with result.transcript_path.open() as transcript:
                report = analyze_cua_transcript(transcript, fixture_url=fixture_url, canvas=canvas)
            final_state = load_state(state_path) or {}
            try:
                message = read_last_message(result.last_message_path)
            except (OSError, ValueError):
                message = {}
            ground_checks = _ground_truth(
                browser_evidence=browser_evidence,
                state=final_state,
                message=message if isinstance(message, dict) else {},
                token=token,
                entry_sentinel=entry_sentinel,
                browser_sentinel=browser_sentinel,
            )
            ground_checks.update(
                actor_model_verified=result.model_identity["verified"] is True,
                desktop_image=report.desktop_image,
                browser_image_after_scroll=report.browser_image_after_scroll,
                canvas_matches=report.canvas_matches,
            )
            ground_failures = [name for name, ok in ground_checks.items() if not ok]
            coverage_summary = report.to_summary()
            coverage_summary["model_identity"] = result.model_identity
            coverage_summary["exit_code"] = result.exit_code
            coverage_summary["installed"] = installed
            coverage_summary["plugin_surface"] = plugin_surface
            coverage_summary["ground_truth"] = ground_checks
            coverage_summary["ground_truth_failures"] = ground_failures
            coverage_summary["ok"] = bool(
                report.ok and not ground_failures and result.exit_code == 0
            )
    finally:
        # Always write the coverage summary + ready marker so the host judge can run
        # and triage even when this deterministic gate failed.
        coverage_summary["run_id"] = args.run_id
        (artifact_dir / "coverage-summary.json").write_text(
            json.dumps(coverage_summary, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        receipt = {
            "artifact_dir": str(artifact_dir),
            "exit_code": result_exit,
            "run_id": args.run_id,
            "inputs": judge_input_digests(artifact_dir),
        }
        for marker in (artifact_dir / "codex-cua-ready.json", artifact_dir.parent / "latest.json"):
            write_json_durably(marker, receipt)

    if not coverage_summary["ok"]:
        problems = report.problems()
        if result_exit != 0:
            problems.append(f"codex exec exited with {result_exit}")
        if ground_failures:
            problems.append(f"ground truth: {', '.join(ground_failures)}")
        print(
            "codex CUA smoke FAILED:\n  " + "\n  ".join(problems) + f"\nartifacts: {artifact_dir}",
            flush=True,
        )
        return 1
    print(f"codex CUA smoke passed: full tool surface exercised; artifacts: {artifact_dir}")
    return 0


def _terminate_process(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()


if __name__ == "__main__":
    raise SystemExit(main())
