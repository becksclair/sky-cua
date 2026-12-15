"""Loopback evidence must establish browser actions independently of agent claims."""

import base64
import io
import json
import sys
import tomllib
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from urllib.request import urlopen

import pytest
from PIL import Image

import live_codex_cua_smoke as smoke
from _cua_coverage import REQUIRED_OPERATIONS, REQUIRED_TOOLS, analyze_cua_transcript
from _model_profiles import TERRA_MODEL, model_identity
from live_codex_cua_smoke import (
    _ground_truth,
    browser_fixture_html,
    build_prompt,
    serve_html_fixture,
)


def test_browser_marker_and_viewport_scroll_require_page_evidence() -> None:
    evidence: dict[str, str] = {}

    def failures() -> list[str]:
        checks = _ground_truth(
            state={},
            browser_evidence=evidence,
            message={"browser_marker_text": "typed", "vision_token": "CUA-TEST"},
            token="CUA-TEST",
            entry_sentinel="entry",
            browser_sentinel="typed",
        )
        return [name for name, ok in checks.items() if not ok]

    with serve_html_fixture(browser_fixture_html(smoke.token_canvas("CUA-TEST")), evidence) as page:
        assert {"browser_marker_matches", "browser_scrolled"} <= set(failures())
        with urlopen(page, timeout=5) as response:
            html = response.read()
        assert b"height:100vh" in html and b"CUA-TEST" not in html and b"drawImage" in html
        base = page.removesuffix("/cua.html")
        for path, data in [("/marker", b"typed"), ("/scroll", b"yes")]:
            with urlopen(base + path, data=data, timeout=5) as response:
                assert response.status == 204
        assert not {"browser_marker_matches", "browser_scrolled", "vision_token_matches"} & set(
            failures()
        )


def test_prompt_requires_all_scored_input_methods() -> None:
    prompt = build_prompt(
        window_title="test",
        fixture_url="about:blank",
        entry_sentinel="entry",
        browser_sentinel="marker",
    )
    assert "or click Submit" not in prompt
    assert "desktop_keyboard type_text" in prompt and "desktop_set_value" in prompt
    assert "or click then" not in prompt


def _event(tool: str, *, data: str | None = None, **args: Any) -> str:
    content = [{"type": "text", "text": "synthetic"}]
    if data is not None:
        content.append({"type": "image", "mimeType": "image/png", "data": data})
    item = {
        "type": "mcp_tool_call",
        "server": "computer-use",
        "tool": tool,
        "arguments": args,
        "status": "completed",
        "result": {"content": content},
    }
    return json.dumps({"type": "item.completed", "item": item})


def _image(token: str = "CUA-ABC123") -> str:
    buffer = io.BytesIO()
    frame = Image.new("RGB", (850, 360), "white")
    frame.paste(smoke.token_canvas(token), (25, 175))
    frame.save(buffer, format="PNG")
    return base64.b64encode(buffer.getvalue()).decode()


@pytest.mark.parametrize("data", [None, "", "!!!", "aGVsbG8="])
def test_browser_image_requires_decodable_pixels_after_scroll_in_fixture_tab(
    data: str | None,
) -> None:
    image = _image()
    lines = [
        _event("browser_navigate", tab_id="t", url="fixture"),
        _event("capture_screen", tab_id="t", surface="browser", data=image),
        _event("browser_scroll", tab_id="t"),
        _event("capture_screen", tab_id="other", surface="browser", data=image),
        _event("capture_screen", tab_id="t", surface="browser", data=data),
    ]
    assert not analyze_cua_transcript(lines, fixture_url="fixture").browser_image_after_scroll
    lines.append(_event("capture_screen", tab_id="t", surface="browser", data=image))
    assert analyze_cua_transcript(lines, fixture_url="fixture").browser_image_after_scroll


@pytest.mark.parametrize(
    ("item", "allowed"),
    [
        ({"type": "tool_call", "tool": "exec"}, True),
        ({"type": "tool_call", "tool": "wait"}, True),
        ({"type": "error", "message": "Falling back from WebSockets to HTTPS transport"}, True),
        ({"type": "tool_call", "tool": "view_image"}, False),
        ({"type": "tool_call", "tool": "local_shell"}, False),
        ({"type": "tool_call", "tool": "image_generation"}, False),
        ({"type": "tool_call"}, False),
    ],
)
def test_cli_events_never_supply_coverage(item: dict[str, str], allowed: bool) -> None:
    report = analyze_cua_transcript([json.dumps({"type": "item.completed", "item": item})])
    assert bool(report.transcript_violations) is not allowed
    assert not report.tools_seen and not report.ok


@pytest.mark.parametrize("line", [_event("doctor"), _event("browser_open", url="")])
def test_valid_diagnostic_calls_and_empty_tab_are_allowed(line: str) -> None:
    assert not analyze_cua_transcript([line], fixture_url="fixture").transcript_violations


def test_error_excerpt_keeps_message_without_image_payload() -> None:
    event = json.loads(_event("capture_screen", data="private"))
    event["item"]["error"] = {"message": "capture failed", "data": "private"}
    report = analyze_cua_transcript([json.dumps(event)])
    assert report.unrecovered_errors[0]["excerpt"] == "capture failed"
    assert "private" not in json.dumps(report.to_summary())


@pytest.mark.parametrize("tool", ["browser_open", "browser_navigate"])
def test_disallow_navigation_to_page_source_or_scripts(tool: str) -> None:
    for url in ("view-source:fixture", "javascript:void(0)", "file:///tmp/answer"):
        report = analyze_cua_transcript([_event(tool, tab_id="t", url=url)], fixture_url="fixture")
        assert report.transcript_violations


@pytest.mark.parametrize("tool", ["browser_eval", "read_file", "ocr"])
def test_shortcuts_invalidate_vision(tool: str) -> None:
    assert analyze_cua_transcript([_event(tool)]).transcript_violations


@pytest.mark.parametrize(
    ("effective", "pixels", "returned", "entry", "passed"),
    [
        (TERRA_MODEL, "CUA-ABC123", "CUA-ABC123", "cua-entry-1234", True),
        ("other", "CUA-ABC123", "CUA-ABC123", "cua-entry-1234", False),
        (None, "CUA-ABC123", "CUA-ABC123", "cua-entry-1234", False),
        (TERRA_MODEL, "CUA-ABC124", "CUA-ABC123", "cua-entry-1234", False),
        (TERRA_MODEL, None, "CUA-ABC123", "cua-entry-1234", False),
        (TERRA_MODEL, "CUA-ABC123", "cua-abc123", "cua-entry-1234", False),
        (TERRA_MODEL, "CUA-ABC123", "CUA-ABC123", "draftcua-entry-1234", False),
    ],
)
def test_actor_gate(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    effective: str | None,
    pixels: str | None,
    returned: str,
    entry: str,
    passed: bool,
) -> None:
    monkeypatch.setattr(sys, "argv", ["smoke", "--run-id", "current"])
    artifacts = tmp_path / "run"
    artifacts.mkdir()
    monkeypatch.delenv("SKY_CUA_MODEL_SUPPORTS_IMAGES", raising=False)
    monkeypatch.setattr(smoke, "require_real_wayland_session", lambda: None)
    client = smoke.installed_plugin_root(tmp_path) / smoke.runtime_binary_path(
        smoke.current_runtime_platform(), "sky-cua-client"
    )
    client.parent.mkdir(parents=True)
    client.write_bytes(b"fixture")
    (tmp_path / "config.toml").write_text("[features]\napps = false\n")
    monkeypatch.setattr(smoke, "make_artifact_dir", lambda _: artifacts)
    monkeypatch.setattr(smoke, "run_pointer_fixture", lambda _: SimpleNamespace(poll=lambda: 0))
    monkeypatch.setattr(smoke, "wait_for_stable_pointer_fixture", lambda *a, **k: {})
    monkeypatch.setattr(smoke, "prepare_chatgpt_plugin_test_home", lambda **k: tmp_path)
    monkeypatch.setattr(smoke.secrets, "token_hex", lambda size: "abc123" if size == 3 else "1234")
    state = dict.fromkeys(
        [
            "clicked",
            "secondary_clicked",
            "drag_completed",
            "dnd_dropped",
            "checkbox_toggled",
            "expander_expanded",
        ],
        True,
    )
    monkeypatch.setattr(
        smoke,
        "load_state",
        lambda _: {
            **state,
            "scroll_events": 1,
            "slider_h_value": 40,
            "entry_text": entry,
        },
    )
    identity = model_identity("codex", effective, provider="openai")

    def fake_exec(*, prompt: str, model: str, **kwargs: Any) -> SimpleNamespace:
        features = tomllib.loads((tmp_path / "config.toml").read_text())["features"]
        assert features["shell_tool"] is False and features["view_image"] is False
        assert model == TERRA_MODEL and "CUA-ABC123" not in prompt
        url = prompt.split("to visit ")[1].splitlines()[0].removesuffix(".")
        for path, data in [("/marker", b"cua-browser-1234"), ("/scroll", b"yes")]:
            with urlopen(url.removesuffix("/cua.html") + path, data=data, timeout=5) as response:
                assert response.status == 204
        lines = [
            _event(tool, operation=operation, surface="browser")
            for tool in REQUIRED_TOOLS - {"browser_navigate"}
            for operation in REQUIRED_OPERATIONS.get(tool, {""})
        ]
        lines.extend(
            [
                _event("browser_navigate", tab_id="t", url=url),
                _event("browser_scroll", tab_id="t"),
                _event(
                    "capture_screen",
                    tab_id="t",
                    surface="browser",
                    data=_image(pixels) if pixels else None,
                ),
                _event("observe", surface="desktop", data=_image("DESKTOP")),
            ]
        )
        transcript = artifacts / "codex-output.jsonl"
        transcript.write_text("\n".join(lines))
        message = artifacts / "last-message.json"
        message.write_text(
            json.dumps(
                {
                    "status": "completed",
                    "vision_token": returned,
                    "desktop_entry_text": "cua-entry-1234",
                    "browser_marker_text": "cua-browser-1234",
                    "browser_input_text": "cua-browser-1234",
                }
            )
        )
        return SimpleNamespace(
            exit_code=0,
            transcript_path=transcript,
            last_message_path=message,
            model_identity=identity,
        )

    monkeypatch.setattr(smoke, "run_codex_exec", fake_exec)
    assert smoke.main() == (0 if passed else 1)
    summary = json.loads((artifacts / "coverage-summary.json").read_text())
    receipt = json.loads((tmp_path / "latest.json").read_text())
    assert receipt["run_id"] == summary["run_id"] == "current"
    assert receipt["inputs"] == smoke.judge_input_digests(artifacts)
    assert summary["model_identity"] == identity
    assert summary["ground_truth"]["browser_image_after_scroll"] is bool(pixels)
    assert summary["ground_truth"]["canvas_matches"] is (pixels == "CUA-ABC123")
    assert summary["ok"] is passed
    assert returned not in json.dumps(summary) and _image() not in json.dumps(summary)


@pytest.mark.parametrize("override", [True, False])
def test_policy_rejects_forced_images_and_other_models_before_setup(
    monkeypatch: pytest.MonkeyPatch,
    override: bool,
) -> None:
    monkeypatch.setattr(sys, "argv", ["smoke"] if override else ["smoke", "--model", "other"])
    if override:
        monkeypatch.setenv("SKY_CUA_MODEL_SUPPORTS_IMAGES", "true")
    monkeypatch.setattr(smoke, "require_real_wayland_session", lambda: pytest.fail("started setup"))
    with pytest.raises(SystemExit):
        smoke.main()


@pytest.mark.parametrize("fmt", ["JPEG", "WEBP", "PNG"])
def test_scrolled_pixels_match_only_the_current_canvas(fmt: str) -> None:
    canvas = smoke.token_canvas("CUA-5234E0")
    frame = Image.new("RGB", (1100, 600), "white")
    frame.paste(canvas, (23, 309))
    buffer = io.BytesIO()
    frame.resize((550, 300)).save(buffer, format=fmt, quality=65)
    pixels = base64.b64encode(buffer.getvalue()).decode()
    lines = [
        _event("browser_navigate", tab_id="t", url="fixture"),
        _event("browser_scroll", tab_id="t"),
        _event("capture_screen", tab_id="t", surface="browser", data=pixels).replace(
            "image/png", f"image/{fmt.lower()}"
        ),
    ]
    assert analyze_cua_transcript(lines, fixture_url="fixture", canvas=canvas).canvas_matches
    stale = smoke.token_canvas("CUA-5234F0")
    assert not analyze_cua_transcript(lines, fixture_url="fixture", canvas=stale).canvas_matches


@pytest.mark.parametrize(
    "fault",
    [
        "marker",
        "summary",
        "transcript",
        "answer",
        "order",
        "build",
        "missing_judge",
        "wrong_judge",
        "score",
        "gate",
        "actor",
        None,
    ],
)
def test_host_judges_only_the_fresh_input_set(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    fault: str | None,
) -> None:
    import _agent_perf_judge
    import live_agent_perf_judge
    import run_gui_testing_vm_smoke as vm
    from _artifact_helpers import sha256_file
    from _cua_coverage import judge_input_digests

    root = tmp_path / "vm"
    remote = root / "artifacts/codex-e2e/codex-cua/20260101T000000Z"
    remote.mkdir(parents=True)
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "cargo"))
    client = tmp_path / "cargo/release/sky-cua-client"
    client.parent.mkdir(parents=True)
    client.write_bytes(b"fixture")
    stale = tmp_path / "target/release/sky-cua-client"
    stale.parent.mkdir(parents=True)
    stale.write_bytes(b"old build")
    receipt: dict[str, Any] = {}
    judge_calls = []

    def actor(*args: Any, codex_cua_run_id: str, **kwargs: Any) -> int:
        assert codex_cua_run_id
        summary = {
            "run_id": "old" if fault == "summary" else codex_cua_run_id,
            "ok": fault != "gate",
            "exit_code": 0,
            "model_identity": model_identity(
                "codex", None if fault == "actor" else TERRA_MODEL, provider="openai"
            ),
            "installed": {
                "client_sha256": sha256_file(stale if fault == "build" else client),
                "symlink": False,
            },
        }
        (remote / "coverage-summary.json").write_text(json.dumps(summary))
        (remote / "codex-output.jsonl").write_text(_event("browser_open"))
        (remote / "last-message.json").write_text('{"status":"completed"}')
        inputs = judge_input_digests(remote)
        receipt.update(
            artifact_dir=str(remote),
            exit_code=0,
            run_id="old" if fault == "marker" else codex_cua_run_id,
            inputs=inputs[::-1] if fault == "order" else inputs,
        )
        if fault in {"transcript", "answer"}:
            name = "codex-output.jsonl" if fault == "transcript" else "last-message.json"
            (remote / name).write_text('{"stale":true}')
        return int(fault == "gate")

    def pull(_host: str, _port: int, _opts: list[str], src: Path, dest: Path) -> bool:
        dest.write_bytes(src.read_bytes())
        return True

    def fake_exec(*, model: str, artifact_dir: Path, prompt: str, **kwargs: Any) -> SimpleNamespace:
        assert model == TERRA_MODEL and "browser_open" in prompt
        assert artifact_dir.name == "judge-run" and artifact_dir.parent.name == "judge"
        judge_calls.append(model)
        effective = {"missing_judge": None, "wrong_judge": "other"}.get(fault or "", model)
        artifact_dir.mkdir()
        message = artifact_dir / "last-message.json"
        message.write_text(json.dumps({"score": 69 if fault == "score" else 70, "pass": True}))
        return SimpleNamespace(
            exit_code=0,
            last_message_path=message,
            model_identity=model_identity("codex", effective, provider="openai"),
        )

    def judge(command: list[str], **kwargs: Any) -> SimpleNamespace:
        assert command[1].endswith("live_agent_perf_judge.py")
        monkeypatch.setattr(sys, "argv", command[1:])
        return SimpleNamespace(returncode=live_agent_perf_judge.main())

    monkeypatch.setenv("SKY_CUA_JUDGE_THRESHOLD", "1")
    monkeypatch.setattr(_agent_perf_judge, "prepare_judge_codex_home", lambda d: d / "home")
    monkeypatch.setattr(_agent_perf_judge, "run_codex_exec", fake_exec)
    monkeypatch.setattr(vm, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(vm, "run_remote_profile", actor)
    monkeypatch.setattr(vm, "read_remote_json", lambda *a: receipt)
    monkeypatch.setattr(vm, "pull_remote_file", pull)
    monkeypatch.setattr(vm.subprocess, "run", judge)
    result = vm.run_codex_cua_judge_profile(
        "fixture",
        22,
        [],
        root,
        headed=False,
        wayland_display="wayland-0",
        desktop_env="KDE",
        sync_codex_settings=False,
    )
    assert result == int(fault is not None)
    assert bool(judge_calls) == (
        fault not in {"marker", "summary", "transcript", "answer", "order", "build"}
    )
    summary = json.loads(next(tmp_path.rglob("host-summary.json")).read_text())
    assert summary["ok"] is (fault is None)
    if judge_calls:
        assert summary["judge_exit"] == int(fault in {"wrong_judge", "missing_judge", "score"})
        assert summary["gate_exit"] == int(fault == "gate")
        assert summary["judge_model_identity"]["verified"] is (
            fault not in {"wrong_judge", "missing_judge"}
        )
        assert summary["threshold"] == 70
