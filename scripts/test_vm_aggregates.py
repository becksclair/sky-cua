"""Exercise the guest dispatcher without a VM, settings sync, or live input."""

import shlex
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

import run_gui_testing_vm_smoke as vm
from run_gui_testing_vm_smoke import (
    CODEX_CUA_JUDGE_DISPATCH,
    VM_PROFILE_DESCRIPTORS,
    curated_profiles,
    parse_arguments,
)

PROFILES = Path(__file__).parent / "testing-vm/profiles"
BASE = (
    "isolated-xpra",
    "wayland-pointer",
    "targeted-screenshot",
    "display-screenshot",
    "session-env",
    "text-readback",
    "codex-desktop",
    "opencode-mcp",
    "pi-mcp",
    "codex-cua",
    "kde-kwin-effect",
)
HEADED = ("kde-plasma", "gnome", "cosmic", "hyprland")


def test_only_direct_codex_cua_runs_the_host_judge() -> None:
    assert {
        name
        for name, profile in VM_PROFILE_DESCRIPTORS.items()
        if profile.dispatch == CODEX_CUA_JUDGE_DISPATCH
    } == {"codex-cua"}


def test_curated_order() -> None:
    assert [profile.name for profile in curated_profiles()] == [
        "codex-desktop",
        "wayland-pointer",
        "session-env",
        "text-readback",
    ]


@pytest.mark.parametrize(
    ("display", "xpra_exit"), [(None, 0), ("", 67), ("wayland-1", 0), ("wayland-1", 42)]
)
def test_all_dispatch(tmp_path: Path, display: str | None, xpra_exit: int) -> None:
    for script in ("run-profile.sh", "all.sh"):
        shutil.copy(PROFILES / script, tmp_path)
    for name in BASE + HEADED:
        assert name in VM_PROFILE_DESCRIPTORS
        assert (PROFILES / f"{name}.sh").is_file()
        stub = tmp_path / f"{name}.sh"
        stub.write_text(
            "#!/bin/sh\n"
            'echo "${0##*/} $*" >> "$HOME/calls"\n'
            'case "$0" in */isolated-xpra.sh) exit "$XPRA_EXIT" ;; esac\n'
        )
        stub.chmod(0o755)
    env = {
        "HOME": str(tmp_path),
        "XDG_RUNTIME_DIR": str(tmp_path / "run"),
        "XPRA_EXIT": str(xpra_exit),
    }
    if display is not None:
        env["HOST_WAYLAND_DISPLAY"] = display
    result = subprocess.run(
        ["bash", str(tmp_path / "run-profile.sh"), "all"],
        env=env,
        check=False,
    )
    calls = (tmp_path / "calls").read_text().splitlines()
    if xpra_exit not in {0, 67}:
        assert result.returncode == xpra_exit
        assert calls == ["isolated-xpra.sh "]
        return

    assert result.returncode == 0
    expected = [f"{name}.sh " for name in BASE]
    if display:
        expected.extend(f"{name}.sh --headed" for name in HEADED)
    assert calls == expected


def test_profile_listing_in_clean_process(tmp_path: Path) -> None:
    result = subprocess.run(
        [
            sys.executable,
            str(PROFILES.parents[1] / "run_gui_testing_vm_smoke.py"),
            "--list-profiles",
        ],
        cwd=tmp_path,
        env={"HOME": str(tmp_path)},
        capture_output=True,
        text=True,
        check=True,
    )
    assert [row.split()[0] for row in result.stdout.splitlines()[1:]] == list(
        VM_PROFILE_DESCRIPTORS
    )


def test_documented_vm_commands() -> None:
    root = PROFILES.parents[2]
    for path in [
        root / "README.md",
        *(root / "docs/operations").glob("*.md"),
        *(root / "docs/features").glob("*.md"),
    ]:
        for line in path.read_text().replace("\\\n", " ").splitlines():
            script = "scripts/run_gui_testing_vm_smoke.py"
            if f" {script} " not in line or line.startswith((" ", "#", "-")):
                continue
            args = shlex.split(line)
            while args and "=" in args[0]:
                args.pop(0)
            assert args[:4] == ["uv", "run", "python", script], (path, line)
            try:
                parse_arguments(args[4:])
            except SystemExit as exc:
                if exc.code != 0:
                    pytest.fail(f"{path}: {line}")


def test_skip_host_build_needs_current_stamp_and_executables(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(vm, "REPO_ROOT", tmp_path)
    release = tmp_path / "target/release"
    release.mkdir(parents=True)
    for name in vm.RUNTIME_PACKAGES:
        binary = release / name
        binary.touch(mode=0o755)
    with pytest.raises(SystemExit, match="stamp"):
        vm.verify_host_runtime_artifacts()
    vm.write_build_stamp(release / "sky-cua-client", repo_root=tmp_path)
    vm.verify_host_runtime_artifacts()
    (release / "sky-cua-service").chmod(0o644)
    with pytest.raises(SystemExit, match="executable"):
        vm.verify_host_runtime_artifacts()
    (tmp_path / "Cargo.toml").write_text("[workspace]")
    with pytest.raises(SystemExit, match="stamp"):
        vm.verify_host_runtime_artifacts()


def test_skip_sync_compares_without_modifying_guest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    if not shutil.which("rsync"):
        pytest.skip("requires rsync")
    local, remote = tmp_path / "host", tmp_path / "guest"
    for root in (local, remote):
        root.mkdir()
        (root / "runner").write_text("aa")
    (local / "artifacts").mkdir()
    (local / "artifacts/ignored").touch()
    monkeypatch.setattr(vm, "REPO_ROOT", local)
    original = vm.checkout_rsync

    def local_rsync(
        target: str, port: int, ssh: list[str], path: Path, *, verify: bool
    ) -> list[str]:
        command = original(target, port, ssh, path, verify=verify)
        assert "--dry-run" in command
        assert command[-1] == f"guest:{remote}/"
        return [*command[:-1], f"{remote}/"]

    monkeypatch.setattr(vm, "checkout_rsync", local_rsync)
    vm.verify_checkout("guest", 22, [], remote)
    (remote / "__pycache__").mkdir()
    (remote / "__pycache__/smoke.pyc").touch()
    vm.verify_checkout("guest", 22, [], remote)
    (remote / "runner").chmod(0o755)
    with pytest.raises(SystemExit, match="--skip-sync"):
        vm.verify_checkout("guest", 22, [], remote)
    (remote / "runner").chmod(0o644)
    (remote / "runner").write_text("bb")
    with pytest.raises(SystemExit, match="--skip-sync"):
        vm.verify_checkout("guest", 22, [], remote)
    assert (remote / "runner").read_text() == "bb"


def test_list_has_no_side_effects_and_settings_are_opt_in(monkeypatch: pytest.MonkeyPatch) -> None:
    defaults = parse_arguments(["--host", "guest"])
    assert not any(
        (
            defaults.skip_host_build,
            defaults.skip_sync,
            defaults.sync_codex_settings,
            defaults.sync_opencode_settings,
            defaults.sync_pi_settings,
        )
    )
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "smoke",
            "--list-profiles",
            "--sync-codex-settings",
            "--sync-opencode-settings",
            "--sync-pi-settings",
        ],
    )
    monkeypatch.setattr(subprocess, "run", lambda *a, **kw: pytest.fail("unexpected subprocess"))
    assert vm.main() == 0
