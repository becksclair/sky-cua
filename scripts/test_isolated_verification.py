"""Exercise the isolated verification harness without SSH, a display or a daemon."""

import argparse
import importlib.util
import json
import os
import shlex
import subprocess
from pathlib import Path
from unittest.mock import Mock

import pytest

SCRIPTS = Path(__file__).resolve().parents[1] / ".agents/skills/verify-sky-cua/scripts"
VERIFY = SCRIPTS / "verify.sh"


def run_harness(tmp_path: Path, commands: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            "bash",
            "-c",
            """
            source "$1"
            ROOT="$HOME"
            SRC="$ROOT/src"
            TARGET="$ROOT/target"
            CLIENT="$TARGET/client"
            SERVICE="$TARGET/service"
            ISOLATED_SOCKET="$ROOT/private.sock"
            mkdir -p "$SRC/crates" "$TARGET" "$XDG_RUNTIME_DIR/sky-cua"
            touch "$SRC/Cargo.lock" "$CLIENT" "$SERVICE"
            chmod +x "$CLIENT" "$SERVICE"
            echo stamp | tee "$ROOT/src-stamp.txt" > "$ROOT/build-stamp.txt"
            host_init() { :; }
            foreign_daemons() { echo operator; }
            isolated_daemon_pid() { echo 123; }
            sleep() { :; }
            isolated() {
              case "$2 ${3:-}" in
                "isolated-desktop ensure")
                  printf 'display=%s\\ngeometry=%s\\nsocket=%s\\n' "$VERIFY_DISPLAY" "$RESOLUTION" "$ISOLATED_SOCKET" ;;
                "isolated-desktop status") cat "$HOME/status" ;;
                "health ") echo health >> "$HOME/calls"; return "${HEALTH_RC:-0}" ;;
                *) return 2 ;;
              esac
            }
            """
            + commands,
            "test",
            str(VERIFY),
        ],
        env={
            "HOME": str(tmp_path),
            "XDG_RUNTIME_DIR": str(tmp_path / "rt"),
            "PATH": os.environ["PATH"],
            "VERIFY_HOST": "local",
            "VERIFY_SRC": str(tmp_path / "src"),
            "VERIFY_DISPLAY": ":97531",
            "VERIFY_RUN_ID": "fixture",
        },
        check=False,
        text=True,
        capture_output=True,
    )


def test_launch_requires_health_even_when_lock_is_held(tmp_path: Path) -> None:
    result = run_harness(tmp_path, "HEALTH_RC=1; cmd_launch")
    assert result.returncode != 0 and "ready:" not in result.stderr
    assert (tmp_path / "calls").read_text().splitlines() == ["health"] * 3
    assert not (tmp_path / "runs/fixture/isolated-daemon.pid").exists()


@pytest.mark.parametrize(
    ("change", "drivable", "probe"),
    [
        (":", True, True),
        ("rm runs/fixture/foreign-daemons-before.txt", False, True),
        ("echo other > runs/fixture/foreign-daemons-before.txt", False, True),
        ("echo changed > src-stamp.txt", False, True),
        ("HEALTH_RC=1", False, True),
        ("sed '/dep_xpra/d' status > new && mv new status", False, True),
        ("echo dep_new=false >> status", False, True),
        ("sed 's/up=true/up=false/' status > new && mv new status", False, False),
    ],
)
def test_drivable_needs_positive_evidence(
    tmp_path: Path, change: str, drivable: bool, probe: bool
) -> None:
    (tmp_path / "status").write_text(
        "up=true\ndisplay=:97531\ngeometry=1280x800\ndep_xpra=true\ndep_openbox=true\n"
        "dep_xdotool=true\ndep_at_spi_bus_launcher=true\ndep_at_spi_registry=true\n"
    )
    result = run_harness(tmp_path, f'cd "$HOME"; cmd_launch; rm calls; {change}; cmd_doctor')
    assert "ready: display=:97531 daemon_pid=123" in result.stderr
    assert (result.returncode == 0) == drivable, result
    assert ("verdict=drivable" in result.stdout) == drivable
    assert (tmp_path / "calls").exists() == probe


def test_remote_cli_preserves_argv(tmp_path: Path) -> None:
    command = 'ssh() { echo "$4"; }; VERIFY_HOST=fixture; main cli get-app-state --name "A & B"'
    result = run_harness(tmp_path, command)
    assert result.returncode == 0
    assert shlex.split(result.stdout)[-4:] == ["cli", "get-app-state", "--name", "A & B"]


@pytest.mark.parametrize(
    ("initial", "value", "output", "exit_code", "passed"),
    [
        ("", "new", "new", "0", True),
        ("new", "new", "new", "0", False),
        (None, "new", "new", "0", False),
        ("", "wrong", "new", "0", False),
        ("", "new", "wrong", "0", False),
        ("", "new", "new", "1", False),
    ],
)
def test_journey_requires_readback_and_app_effect(
    tmp_path: Path, initial: str | None, value: str, output: str, exit_code: str, passed: bool
) -> None:
    spec = importlib.util.spec_from_file_location("drive_isolated", SCRIPTS / "drive_isolated.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    recorder = module.Recorder(tmp_path)
    recorder.journey = "semantic"
    entry = {"value": value, "semantic_actions": ["set_value"], "role": "text"}
    response = {"result": {"semantic_projection": {"elements": [entry]}}}
    client = Mock()
    client.tools_call.return_value = {"structuredContent": response}
    driver = module.Driver(argparse.Namespace(timeout=1), client, recorder)
    driver.windows_with = lambda _: (False, {})
    driver.readback("dialog", "new", initial)
    assert client.tools_call.call_args.args[1] == "observe"
    (tmp_path / "out").write_text(output)
    (tmp_path / "rc").write_text(exit_code)
    driver.confirm_side_effect("dialog", "new", tmp_path / "out", tmp_path / "rc")
    assert (module.finish(recorder, ("semantic",)) == 0) == passed
    assert json.loads((tmp_path / "summary.json").read_text())["passed"] == passed


@pytest.mark.parametrize(
    ("failure", "expected"),
    [
        ("build", "sync build"),
        ("launch", "sync build launch teardown pull"),
        ("drive", "sync build launch doctor drive teardown pull"),
        ("", "sync build launch doctor drive teardown pull"),
    ],
)
def test_all_preserves_failure_and_runs_cleanup(
    tmp_path: Path, failure: str, expected: str
) -> None:
    step = tmp_path / "step"
    step.write_text('#!/bin/bash\necho "$1"\n[[ "$1" != "$FAIL_STEP" ]]\n')
    step.chmod(0o755)
    result = subprocess.run(
        ["bash", "-c", 'source "$1"; cmd_all', str(step), str(VERIFY)],
        env={**os.environ, "FAIL_STEP": failure, "VERIFY_HOST": "local"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.stdout.split() == expected.split()
    assert result.returncode == int(bool(failure))


@pytest.mark.parametrize(
    ("change", "expected"),
    [
        ("cmd_teardown", True),
        ("rm runs/fixture/foreign-daemons-before.txt", False),
        ("foreign_daemons() { echo changed; }", False),
        ('touch "$XDG_RUNTIME_DIR/sky-cua/isolated-atspi-97531.json"', False),
        ("xpra() { return 0; }", False),
    ],
)
def test_teardown_checks_residue_and_foreign_daemons(
    tmp_path: Path, change: str, expected: bool
) -> None:
    result = run_harness(
        tmp_path,
        """
        cd "$HOME"
        cmd_launch
        isolated_daemon_pid() { :; }
        isolated() { [[ "$2 $3" == "isolated-desktop stop" ]]; }
        xpra() { return 1; }
        """
        + change
        + "\ncmd_teardown",
    )
    assert (result.returncode == 0) == expected, result
    assert (tmp_path / "runs/fixture/teardown.txt").is_file()


def test_repeated_cli_calls_retain_distinct_evidence(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        cmd_launch
        date() { echo 120000; }
        isolated() { echo "$3"; }
        cmd_cli observe first
        cmd_cli observe second
    """,
    )
    assert result.returncode == 0, result.stderr
    files = (tmp_path / "runs/fixture").glob("cli-120000-observe-*.out")
    assert sorted(file.read_text().strip() for file in files) == ["first", "second"]
