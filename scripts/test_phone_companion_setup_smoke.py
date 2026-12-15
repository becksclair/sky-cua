"""Unit tests for the phone-companion setup smoke's pure helpers.

These cover the tool-evidence parsing, the device-side ground-truth parsers, the
safe cold-reset list math, and the proof-condition logic — all without a device,
agent CLI, or MCP server.
"""

from __future__ import annotations

import pytest

import live_phone_companion_setup_smoke as setup
from _agent_route import SkyToolCall


def test_agent_setup_prompt_names_serial_and_required_tools() -> None:
    prompt = setup.agent_setup_prompt("emulator-5554")
    assert "emulator-5554" in prompt
    for tool, operation in setup.REQUIRED_AGENT_CALLS:
        assert tool in prompt
        assert operation in prompt
    assert "do not shell out to adb" in prompt


def test_redaction_keeps_phone_tool_names() -> None:
    import _agent_mcp_smoke

    # Tool names are non-sensitive: the redaction must keep phone tool identities
    # (any namespace spelling) so a phone smoke can prove the agent used them.
    for name in (
        "phone_connect",
        "sky_cua_phone_install_companion",
        "sky-cua_phone_connect",
        "mcp__sky-cua__phone_companion_status",
    ):
        assert _agent_mcp_smoke.safe_tool_identity_field("tool", name), name
    assert not _agent_mcp_smoke.safe_tool_identity_field("tool", "bash")
    assert not _agent_mcp_smoke.safe_tool_identity_field("tool", "read")


def test_proc_net_has_listening_port_matches_rpc_port() -> None:
    proc_net = (
        "  sl  local_address rem_address   st\n"
        "   0: 0100007F:BA43 00000000:0000 0A 00000000:00000000\n"
        "   1: 0100007F:1F90 00000000:0000 0A 00000000:00000000\n"
    )
    assert setup.proc_net_has_listening_port(proc_net, "BA43")
    assert not setup.proc_net_has_listening_port(proc_net, "BA44")


def test_proc_net_has_listening_port_case_insensitive() -> None:
    proc_net = "   0: 0100007F:ba43 00000000:0000 0A\n"
    assert setup.proc_net_has_listening_port(proc_net, "BA43")


def test_accessibility_service_bound() -> None:
    dump = (
        "     Enabled services:{{com.skycua.phonecompanion/"
        "com.skycua.phonecompanion.service.SkyAccessibilityService}}\n"
    )
    assert setup.accessibility_service_bound(dump, setup.ACCESSIBILITY_COMPONENT)
    assert not setup.accessibility_service_bound(
        "Enabled services:{}", setup.ACCESSIBILITY_COMPONENT
    )


def test_notification_listener_bound() -> None:
    dump = (
        "      ComponentInfo{com.skycua.phonecompanion/"
        "com.skycua.phonecompanion.service.SkyNotificationListenerService} (user 0): "
        "android.service.notification.INotificationListener$Stub$Proxy@d86af2f\n"
    )
    assert setup.notification_listener_bound(dump, setup.NOTIFICATION_COMPONENT)
    assert not setup.notification_listener_bound("nothing here", setup.NOTIFICATION_COMPONENT)


def test_accessibility_list_without_removes_only_our_component() -> None:
    other = "com.google.android.marvin.talkback/com.google.android.marvin.talkback.TalkBackService"
    existing = f"{other}:{setup.ACCESSIBILITY_COMPONENT}"
    assert setup.accessibility_list_without(existing, setup.ACCESSIBILITY_COMPONENT) == other


def test_accessibility_list_without_handles_null_and_empty() -> None:
    assert setup.accessibility_list_without("null", setup.ACCESSIBILITY_COMPONENT) == ""
    assert setup.accessibility_list_without("", setup.ACCESSIBILITY_COMPONENT) == ""
    assert (
        setup.accessibility_list_without(
            setup.ACCESSIBILITY_COMPONENT, setup.ACCESSIBILITY_COMPONENT
        )
        == ""
    )


def test_accessibility_list_without_matches_short_form() -> None:
    short = f"{setup.COMPANION_PACKAGE}/.service.SkyAccessibilityService"
    assert setup.accessibility_list_without(short, setup.ACCESSIBILITY_COMPONENT) == ""


def test_companion_setup_complete() -> None:
    complete = {
        "installed": True,
        "rpc_reachable": True,
        "accessibility_enabled": True,
        "notification_listener_enabled": True,
    }
    assert setup.companion_setup_complete(complete).ok
    partial = {**complete, "rpc_reachable": False, "accessibility_enabled": False}
    check = setup.companion_setup_complete(partial)
    assert not check.ok
    assert set(check.missing) == {"rpc_reachable", "accessibility_enabled"}


def test_ground_truth_setup_complete_and_missing() -> None:
    good = setup.GroundTruth(
        companion_installed=True,
        companion_version="0.1.1",
        accessibility_bound=True,
        notification_bound=True,
        rpc_listening=True,
    )
    assert good.setup_complete
    assert good.missing == ()
    bad = setup.GroundTruth(
        companion_installed=True,
        companion_version=None,
        accessibility_bound=False,
        notification_bound=True,
        rpc_listening=False,
    )
    assert not bad.setup_complete
    assert set(bad.missing) == {"accessibility_bound", "rpc_listening"}


def test_format_result_line() -> None:
    results = [
        setup.step_pass("device", "serial=emulator-5554"),
        setup.step_skip("agent_tool_evidence", "missing=phone_install_companion"),
        setup.step_fail("ground_truth", "missing=rpc_listening"),
    ]
    line = setup.format_result_line(results)
    assert line == "RESULT phone_companion_setup_smoke passed=1 skipped=1 failed=1"


def test_resolve_serial_prefers_explicit() -> None:
    options = setup.SetupSmokeOptions(serial="emulator-5554")
    assert setup.resolve_serial(options, "adb") == "emulator-5554"


def test_resolve_serial_single_device(monkeypatch) -> None:
    def fake_run(*_args, **_kwargs):
        return type("P", (), {"stdout": "List of devices attached\nemulator-5554\tdevice\n"})()

    monkeypatch.setattr(setup.subprocess, "run", fake_run)
    assert setup.resolve_serial(setup.SetupSmokeOptions(), "adb") == "emulator-5554"


def test_resolve_serial_skips_when_none_or_ambiguous(monkeypatch) -> None:
    def none_run(*_args, **_kwargs):
        return type("P", (), {"stdout": "List of devices attached\n"})()

    monkeypatch.setattr(setup.subprocess, "run", none_run)
    with pytest.raises(setup.SetupSkip, match="no authorized adb device"):
        setup.resolve_serial(setup.SetupSmokeOptions(), "adb")

    def two_run(*_args, **_kwargs):
        return type(
            "P",
            (),
            {"stdout": "List of devices attached\nemulator-5554\tdevice\n1.2.3.4:5555\tdevice\n"},
        )()

    monkeypatch.setattr(setup.subprocess, "run", two_run)
    with pytest.raises(setup.SetupSkip, match="2 devices attached"):
        setup.resolve_serial(setup.SetupSmokeOptions(), "adb")


def test_options_from_args_round_trip() -> None:
    parser = setup.build_parser()
    args = parser.parse_args(
        ["--driver", "direct", "--cold-reset", "services", "--serial", "x", "--no-build"]
    )
    options = setup.options_from_args(args)
    assert options.driver == "direct"
    assert options.cold_reset == "services"
    assert options.serial == "x"
    assert options.build_companion is False
    assert options.agent == setup.DEFAULT_AGENT


def test_default_options() -> None:
    options = setup.options_from_args(setup.build_parser().parse_args([]))
    assert options.driver == setup.DRIVER_AGENT
    assert options.agent == "pi"
    assert options.allow_physical_device is False
    assert options.cold_reset == setup.COLD_RESET_FULL
    assert options.build_companion is True


def test_required_calls_need_the_right_operation_and_success() -> None:
    connect = SkyToolCall("phone_connection", "connect", True)
    install = SkyToolCall("phone_setup", "install_companion", True)
    assert setup.missing_agent_calls([connect, install]) == ()
    assert setup.missing_agent_calls([]) == (
        "phone_connection.connect",
        "phone_setup.install_companion",
    )
    assert setup.missing_agent_calls(
        [connect, SkyToolCall("phone_setup", "install_companion", False)]
    ) == ("phone_setup.install_companion",)
    assert setup.missing_agent_calls(
        [connect, SkyToolCall("phone_setup", "open_settings", True)]
    ) == ("phone_setup.install_companion",)


@pytest.mark.parametrize("driver", [setup.DRIVER_AGENT, setup.DRIVER_DIRECT])
@pytest.mark.parametrize("qemu", ["", "0"])
def test_physical_device_is_refused_before_any_change(
    monkeypatch: pytest.MonkeyPatch, driver: str, qemu: str
) -> None:
    commands: list[list[str]] = []

    def fake_adb(_adb: str, _serial: str, args: list[str], **_kwargs: object) -> str:
        commands.append(args)
        return qemu

    monkeypatch.setattr(setup, "prepare_route", lambda *_: object())
    monkeypatch.setattr(setup, "adb_binary", lambda: "adb")
    monkeypatch.setattr(setup, "_run_adb", fake_adb)

    results = setup.run_setup_smoke(
        setup.SetupSmokeOptions(driver=driver, serial="device"), emit=lambda _: None
    )

    assert [result.failed for result in results] == [True]
    assert "--allow-physical-device" in results[0].detail
    assert commands == [["shell", "getprop", "ro.boot.qemu"]]


def test_emulator_or_opt_in_is_allowed(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(setup, "_run_adb", lambda *_: "1\n")
    setup.require_allowed_device("adb", "emulator-5554", allow_physical=False)
    monkeypatch.setattr(setup, "_run_adb", lambda *_: "")
    setup.require_allowed_device("adb", "device", allow_physical=True)


def test_direct_driver_needs_no_model_route(monkeypatch: pytest.MonkeyPatch) -> None:
    def no_route(*_args: object) -> None:
        raise AssertionError("direct mode must not check a model route")

    monkeypatch.setattr(setup, "prepare_route", no_route)
    monkeypatch.setattr(setup, "adb_binary", lambda: None)
    results = setup.run_setup_smoke(
        setup.SetupSmokeOptions(driver=setup.DRIVER_DIRECT), emit=lambda _: None
    )
    assert [result.skipped for result in results] == [True]
