"""Exercise the isolated verification harness without SSH, a display or a daemon."""

import argparse
import importlib.util
import json
import os
import shlex
import subprocess
import sys
from pathlib import Path
from unittest.mock import Mock

import pytest

SCRIPTS = Path(__file__).resolve().parents[1] / ".agents/skills/verify-sky-cua/scripts"
VERIFY = SCRIPTS / "verify.sh"


def load_driver():
    spec = importlib.util.spec_from_file_location("drive_isolated", SCRIPTS / "drive_isolated.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_harness(tmp_path: Path, commands: str) -> subprocess.CompletedProcess[str]:
    if sys.platform != "linux" and "cmd_launch" in commands:
        pytest.skip("cmd_launch is verify.sh's Linux-only host side (flock, stat -c, /proc)")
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
            source_digest() { sha256sum "$SRC/Cargo.lock"; }
            [[ "$OSTYPE" != linux* ]] || build_stamp > "$TARGET/build-stamp.txt"
            host_init() { :; }
            foreign_daemons() { echo operator; }
            isolated_daemon_pid() { echo 123; }
            sleep() { :; }
            isolated() {
              if [[ "$1" == setsid ]]; then shift 2; fi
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
        ("echo changed > src/Cargo.lock", False, False),
        ("echo changed > runs/fixture/build-stamp.txt", False, False),
        ("echo 456 > runs/fixture/isolated-daemon.pid", False, False),
        ("VERIFY_EXPECTED=wrong", False, False),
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


def test_isolated_commands_disable_the_shared_cursor_overlay(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        source "$1"
        export SKY_CUA_OVERLAY_BACKEND=auto
        isolated printenv SKY_CUA_OVERLAY_BACKEND
        """,
    )
    assert result.returncode == 0 and result.stdout.strip() == "none"


def test_host_defaults_to_local(tmp_path: Path) -> None:
    result = run_harness(tmp_path, 'unset VERIFY_HOST; source "$1"; echo "$VERIFY_HOST"')
    assert result.stdout.strip() == "local"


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
    module = load_driver()
    recorder = module.Recorder(tmp_path)
    recorder.journey = "semantic"
    entry = {"value": value, "semantic_actions": ["set_value"], "role": "text"}
    response = {"result": {"semantic_projection": {"elements": [entry]}}}
    client = Mock()
    client.tools_call.return_value = {
        "structuredContent": response,
        "content": [{"type": "image", "mimeType": "image/png", "data": "eA=="}],
    }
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
        ("doctor", "sync build launch doctor teardown pull"),
        ("drive", "sync build launch doctor drive teardown pull"),
        ("", "sync build launch doctor drive teardown pull"),
    ],
)
def test_all_preserves_failure_and_runs_cleanup(
    tmp_path: Path, failure: str, expected: str
) -> None:
    step = tmp_path / "step"
    step.write_text('#!/bin/bash\necho "$@"\n[[ "$1" != "$FAIL_STEP" ]]\n')
    step.chmod(0o755)
    result = subprocess.run(
        ["bash", "-c", 'source "$1"; cmd_all --journey smoke', str(step), str(VERIFY)],
        env={**os.environ, "FAIL_STEP": failure, "VERIFY_HOST": "local"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.stdout.splitlines() == [
        "drive --journey smoke" if step == "drive" else step for step in expected.split()
    ]
    assert result.returncode == int(bool(failure))


@pytest.mark.parametrize(
    ("change", "expected"),
    [
        (":", True),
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


@pytest.mark.parametrize(
    "change",
    [
        'echo y > "$SRC/crates/lib.rs"; touch -d @1000000000 "$SRC/crates/lib.rs"',
        'rm "$SRC/crates/lib.rs"',
        'touch "$SRC/crates/new.rs"',
        'echo x > "$SRC/Cargo.toml"',
        'echo x > "$SRC/resources/extension.js"',
        'echo x > "$SRC/packages/browser-use/fixtures/browse.json"',
        'echo x > "$SERVICE"',
        'rm "$CLIENT"',
    ],
)
def test_drive_refuses_changed_inputs_or_binaries(tmp_path: Path, change: str) -> None:
    result = run_harness(
        tmp_path,
        """
        source_digest() { python3 "$SCRIPT_DIR/source_digest.py" "$SRC"; }
        mkdir -p "$SRC/resources" "$SRC/packages/browser-use/fixtures"
        echo x > "$SRC/crates/lib.rs"
        build_stamp > "$TARGET/build-stamp.txt"
        cmd_launch
        isolated() { touch "$ROOT/driven"; }
        """
        + change
        + "\ncmd_drive --journey smoke",
    )
    assert result.returncode != 0 and "stale build" in result.stderr
    assert not (tmp_path / "driven").exists()


def test_teardown_refuses_another_owner(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        cmd_launch
        isolated() { touch "$ROOT/stopped"; }
        VERIFY_OWNER=999 cmd_teardown
        """,
    )
    assert result.returncode != 0 and "another run" in result.stderr
    assert not (tmp_path / "stopped").exists()


def test_drive_passes_selected_journeys_to_one_session(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        cmd_launch
        isolated() { printf '%s\\n' "$*"; }
        cmd_drive --journey semantic --journey keyboard
        """,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.count("drive_isolated.py") == 1
    assert result.stdout.rstrip().endswith("--journey semantic --journey keyboard")


def test_drive_resolves_python_before_isolating(tmp_path: Path) -> None:
    # Like a mise shim, this python3 refuses to run under the private config directory.
    shim = tmp_path / "shims/python3"
    shim.parent.mkdir()
    shim.write_text(
        '#!/bin/sh\n[ "$XDG_CONFIG_HOME" != "$HOME/config" ] || exit 1\n'
        f'exec {shlex.quote(sys.executable)} "$@"\n'
    )
    shim.chmod(0o755)
    driver = tmp_path / "src/.agents/skills/verify-sky-cua/scripts/drive_isolated.py"
    driver.parent.mkdir(parents=True)
    driver.write_text("import os\nprint(os.environ['XDG_CONFIG_HOME'])\n")
    result = run_harness(
        tmp_path,
        """
        source "$1"
        host_init() { :; }
        require_run() { :; }
        PATH="$HOME/shims:$PATH"
        cmd_drive
        """,
    )
    assert result.returncode == 0, result
    assert result.stdout.strip() == str(tmp_path / "config")


def test_failed_window_query_is_not_proof_of_disappearance(tmp_path: Path) -> None:
    module = load_driver()
    client = Mock()
    client.tools_call.return_value = {"isError": True}
    driver = module.Driver(argparse.Namespace(timeout=1), client, module.Recorder(tmp_path))
    with pytest.raises(RuntimeError, match="window list"):
        driver.windows_with("dialog")


def test_rebuild_refuses_an_active_run(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        touch "$SRC/Cargo.toml"
        cmd_launch
        cmd_build
        """,
    )
    assert result.returncode != 0 and "teardown the active run" in result.stderr


@pytest.mark.parametrize("owned", [True, False])
def test_replacement_fails_run_but_only_our_replacement_is_stopped(
    tmp_path: Path, owned: bool
) -> None:
    result = run_harness(
        tmp_path,
        """
        cmd_launch
        isolated_daemon_pid() { if [[ ! -e "$ROOT/stopped" ]]; then echo 9999999; fi; }
        isolated() { touch "$ROOT/stopped"; }
        xpra() { return 1; }
        """
        + f"belongs_to_run() {{ {str(owned).lower()}; }}\ncmd_teardown",
    )
    assert result.returncode != 0
    assert (tmp_path / "stopped").exists() == owned
    assert (tmp_path / "runs/fixture/replacement.pid").exists() == owned


def test_remote_digest_matches_sync_file_selection(tmp_path: Path) -> None:
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    (tmp_path / "crates").mkdir()
    (tmp_path / ".gitignore").write_text("*.swp\n")
    source = tmp_path / "crates/new.rs"
    source.write_text("before")

    def fingerprint() -> bytes:
        return subprocess.check_output(
            ["python3", SCRIPTS / "source_digest.py", tmp_path, "--synced"]
        )

    initial = fingerprint()
    (tmp_path / "crates/editor.swp").touch()
    assert fingerprint() == initial
    source.write_text("after")
    assert fingerprint() != initial


def test_doctor_propagates_evidence_failure(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        cmd_launch
        tee() { cat; return 73; }
        cmd_doctor
        """,
    )
    assert result.returncode == 73


def test_deleted_service_is_still_ours(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        source "$1"
        pgrep() { echo "$$"; }
        readlink() { echo "$SERVICE (deleted)"; }
        foreign_daemons
        service_pid_alive "$$"
        """,
    )
    assert result.returncode == 0 and not result.stdout


def test_interrupted_ensure_waits_for_record(tmp_path: Path) -> None:
    result = run_harness(
        tmp_path,
        """
        printf '%10d\\n' 42 > "$HOME/lock"
        sleep() { echo '{"x_server":{"identity":{"pid":42}}}' > "$HOME/record"; }
        recover_x_pid "$HOME/lock" "$HOME/record" "$HOME/saved"
        cmp "$HOME/lock" "$HOME/saved"
        """,
    )
    assert result.returncode == 0, result
