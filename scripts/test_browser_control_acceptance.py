"""Process-level deterministic acceptance for the persistent browser owner."""

from __future__ import annotations

import json
import os
import subprocess
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest

from _browser_control_acceptance import (
    BrowserControlHarness,
    browser_request,
    debug_service_binary,
    verify_callers,
)

REPO_ROOT = Path(__file__).resolve().parents[1]


def _require_debug_service() -> Path:
    binary = debug_service_binary(REPO_ROOT)
    if not binary.is_file():
        pytest.skip(
            f"deterministic browser-control acceptance requires {binary}; "
            "build it with `cargo build -p sky-cua-service`"
        )
    return binary


@pytest.fixture(params=[None, "browse"])
def harness(tmp_path: Path, request: pytest.FixtureRequest) -> Iterator[BrowserControlHarness]:
    _require_debug_service()
    with BrowserControlHarness(REPO_ROOT, tmp_path / "test", mode=request.param) as value:
        yield value


def _raw_params(session: str, tab: str | None = None) -> dict[str, Any]:
    params: dict[str, Any] = {
        "session_id": session,
        "thread_id": f"thread-{session}",
        "turn_id": f"turn-{session}",
    }
    if tab is not None:
        params["tabId"] = tab
    return params


def test_browse_and_js_ingress_share_the_paired_backend(harness: BrowserControlHarness) -> None:
    assert harness.control_plane_status()["migration_mode"] == "browse"
    with harness.codex_client() as client:
        identity = client.call("getInfo", _raw_params("js"))["result"]
        assert identity["metadata"]["provider"] == "browse"
        assert identity["metadata"]["skyCuaBridgeTransport"] == "opencode_browse"
        assert "error" in client.call("executeCdp", _raw_params("js", "other"))
        opened = client.call(
            "createTab", {**_raw_params("js"), "browser_id": identity["id"], "type": "create_tab"}
        )
        assert "result" in opened, opened
    assert (harness.runtime_dir / "calls").read_text().splitlines().count("tabs.new") == 1
    assert harness.restart_service()["ready"]
    assert (harness.runtime_dir / "calls").read_text().splitlines().count("tabs.new") == 1


def test_explicit_ordinary_provenance_groups(
    harness: BrowserControlHarness,
) -> None:
    callers = ["open_code", "pi", "direct_mcp"]
    clients = [harness.ordinary_client(f"ordinary-{caller}") for caller in callers]
    try:
        for index, (caller, client) in enumerate(zip(callers, clients, strict=True)):
            response = client.call(
                browser_request(
                    caller,
                    f"connection-{caller}",
                    f"operation-{caller}",
                    {"type": "open", "url": f"https://{caller}.test"},
                    session_id=f"session-{caller}",
                    thread_id=f"thread-{index}",
                )
            )
            assert response.get("type") == "browser", response

        assert (harness.runtime_dir / "calls").read_text().splitlines().count("tabs.new") == len(
            callers
        )
        assert harness.control_plane_status()["client_count"] >= len(callers)
    finally:
        for client in clients:
            client.close()


@pytest.mark.parametrize("caller", ["direct_mcp", "legacy_unknown"])
def test_generic_sessions_cannot_see_or_navigate_each_others_tabs(
    harness: BrowserControlHarness, caller: str
) -> None:
    def request(session: str, action: str, **args: str) -> dict[str, Any]:
        frame = browser_request(caller, session, f"{session}-{action}", {"type": action, **args})
        if caller == "legacy_unknown":
            provenance = frame["context"]["provenance"]
            provenance["source"] = "legacy_fallback"
            provenance.pop("declared_caller")
            provenance["client_info"]["name"] = "Example MCP client"
        return frame

    with harness.ordinary_client("first") as first, harness.ordinary_client("second") as second:
        opened = first.call(request("first", "open", url="https://first.test"))
        tab_id = opened["response"]["response"]["tab"]["tab_id"]
        listed = second.call(request("second", "list_tabs"))
        assert listed["response"]["response"]["tabs"] == []
        refused = second.call(
            request("second", "navigate", tab_id=tab_id, url="https://other.test")
        )
        assert refused["code"] == "BrowserOwnershipRejected"
        (tab,) = first.call(request("first", "list_tabs"))["response"]["response"]["tabs"]
        assert (tab["tab_id"], tab["url"]) == (tab_id, "https://first.test")


def test_live_profile_edits_require_restart_without_dispatch(
    harness: BrowserControlHarness,
) -> None:
    client = debug_service_binary(REPO_ROOT).with_name("sky-cua-client")
    if not client.is_file():
        pytest.skip("build sky-cua-client for fresh-client startup acceptance")
    config = harness.runtime_dir / "machine-config.toml"
    original = config.read_text()
    env = {
        **{k: v for k, v in os.environ.items() if not k.startswith("SKY_CUA_")},
        "SKY_CUA_SERVICE_SOCKET_PATH": str(harness.service_socket),
        "SKY_CUA_CODEX_BROWSER_SOCKET_PATH": str(harness.codex_socket),
        "SKY_CUA_CONFIG_PATH": str(config),
        "SKY_CUA_SURFACES": "browser",
        "SKY_CUA_REPO_ROOT": str(REPO_ROOT),
        "XDG_RUNTIME_DIR": str(harness.runtime_dir),
    }

    def start() -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [client, "mcp"],
            env=env,
            input="",
            text=True,
            capture_output=True,
            timeout=15,
            check=False,
        )

    # Save the fixture's verified pairing as Default, then restart with a
    # different explicit override. Both pairings are live and have the same name.
    state = harness.runtime_dir / "state"
    state.write_text(
        json.dumps({**json.loads(state.read_text()), "links": [{"id": "test"}, {"id": "team"}]})
    )
    with harness.codex_client() as setup:
        opened = setup.call(
            "createTab", {**_raw_params("setup"), "browser_id": "browse:test", "type": "create_tab"}
        )
        assert "result" in opened
    binding = config.with_suffix(".toml.browse-override-test.json").read_bytes()
    config.with_suffix(".toml.browse-Brave-Default.json").write_bytes(binding)
    default = original.replace('browse_id = "test"\nbrowse_name = "Fixture"\n', "")
    override = original.replace('browse_id = "test"', 'browse_id = "team"')
    config.write_text(override)
    assert harness.restart_service()["ready"]
    assert start().returncode == 0
    assert harness.process is not None
    original_process = harness.process
    with harness.codex_client() as raw, harness.ordinary_client("health") as health:
        identity = raw.call("getInfo", _raw_params("js"))["result"]
        assert identity["id"] == "browse:team"
        for edited in (original, override.replace('"Fixture"', '"Renamed"'), default):
            assert edited != override
            config.write_text(edited)
            attempt = start()
            assert attempt.returncode != 0 and "restart" in attempt.stderr.lower()
            info = json.dumps(health.call({"type": "health"}))
            assert "browse_restart_required" in info
            for private in ("team", "Renamed", "Fixture", "browse_id"):
                assert private not in info and private not in attempt.stderr
            result = raw.call(
                "createTab",
                {**_raw_params("js"), "browser_id": identity["id"], "type": "create_tab"},
            )
            assert "restart" in str(result).lower()
            assert "team" not in str(result) and "Renamed" not in str(result)
            assert original_process.poll() is None
            assert (harness.runtime_dir / "calls").read_text().splitlines().count("tabs.new") == 1
    assert harness.restart_service()["ready"]
    assert start().returncode == 0
    with harness.codex_client() as fresh:
        assert fresh.call("getInfo", _raw_params("fresh"))["result"]["id"] == "browse:test"


def test_codex_preserves_browse_timeout(harness: BrowserControlHarness) -> None:
    with harness.codex_client() as codex, harness.ordinary_client("peer") as peer:
        assert codex.call("getInfo", _raw_params("js"))["result"]["id"] == "browse:test"
        # Check after a reply because the frame reader used to reset the timeout.
        assert codex._socket.gettimeout() == peer._socket.gettimeout() == 20


def test_three_callers_reconnect_and_recover(harness: BrowserControlHarness) -> None:
    def connect(tabs: dict[str, str] | None = None) -> tuple[str, dict[str, str]]:
        return verify_callers(
            harness.service_socket,
            harness.codex_socket,
            "http://127.0.0.1:8080",
            {"id": "test", "name": "Fixture", "version": "0.4.0"},
            "initial",
            tabs,
        )

    generation, tabs = connect()
    assert connect(tabs)[0] == generation
    restarted = harness.restart_service()["daemon_generation"]
    assert restarted != generation and connect(tabs)[0] == restarted
    calls = (harness.runtime_dir / "calls").read_text().splitlines()
    assert calls.count("tabs.new") == 3 and "navigate" not in calls
