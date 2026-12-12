"""Process-level deterministic acceptance for the persistent browser owner."""

from __future__ import annotations

from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest

from _browser_control_acceptance import (
    BrowserControlHarness,
    browser_request,
    debug_service_binary,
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
    callers = ["open_claw", "open_code", "pi", "direct_mcp"]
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
