"""Exercise the guest dispatcher without a VM, settings sync, or live input."""

import shlex
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

import build_plugin
import run_gui_testing_vm_smoke as vm
from run_gui_testing_vm_smoke import (
    CODEX_CUA_JUDGE_DISPATCH,
    VM_PROFILE_DESCRIPTORS,
    curated_profiles,
    parse_arguments,
)

PROFILES = Path(__file__).parent / "testing-vm/profiles"
linux_guest = pytest.mark.skipif(
    sys.platform != "linux", reason="the session guard is Linux guest code (bash 4, Xorg)"
)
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


def run_profile(tmp_path: Path, profile: str, xpra_exit: int = 0) -> tuple[int, list[str]]:
    """Dispatch through the real scripts, with a stub for each profile that they may call."""
    for script in PROFILES.glob("*.sh"):
        if script.name in {"run-profile.sh", "all.sh"}:
            shutil.copy(script, tmp_path)
            continue
        stub = tmp_path / script.name
        stub.write_text(
            "#!/bin/sh\n"
            'echo "${0##*/} $*" >> "$HOME/calls"\n'
            'case "$0" in */isolated-xpra.sh) exit "$XPRA_EXIT" ;; esac\n'
        )
        stub.chmod(0o755)
    result = subprocess.run(
        ["bash", str(tmp_path / "run-profile.sh"), profile, "--run-id", "one two"],
        env={
            "HOME": str(tmp_path),
            "XDG_RUNTIME_DIR": str(tmp_path / "run"),
            "XPRA_EXIT": str(xpra_exit),
        },
        check=False,
    )
    calls = tmp_path / "calls"
    return result.returncode, calls.read_text().splitlines() if calls.exists() else []


@pytest.mark.parametrize("xpra_exit", [0, 67, 42])
def test_all_dispatch(tmp_path: Path, xpra_exit: int) -> None:
    assert set(BASE) <= set(VM_PROFILE_DESCRIPTORS)
    returncode, calls = run_profile(tmp_path, "all", xpra_exit)
    if xpra_exit == 42:
        assert returncode == xpra_exit
        assert calls == ["isolated-xpra.sh "]
    else:
        assert returncode == 0
        assert calls == [f"{name}.sh " for name in BASE]


@pytest.mark.parametrize(
    "profile",
    [
        name
        for name, descriptor in VM_PROFILE_DESCRIPTORS.items()
        if descriptor.dispatch in {"remote", CODEX_CUA_JUDGE_DISPATCH} and name != "all"
    ]
    + ["kde", "kde-kwin-effect-system-install"],
)
def test_every_guest_profile_reaches_its_script(tmp_path: Path, profile: str) -> None:
    aliases = {"computer-use": "wayland-pointer", "kde": "kde-kwin-effect"}
    script = aliases.get(profile, profile)
    assert run_profile(tmp_path, profile) == (0, [f"{script}.sh --run-id one two"])


@pytest.mark.parametrize("profile", ["gnome", "run-profile", "_session", "no-such-profile"])
def test_unknown_guest_profile_fails(tmp_path: Path, profile: str) -> None:
    assert run_profile(tmp_path, profile) == (64, [])


@linux_guest
def test_profiles_refuse_to_run_without_a_real_session(tmp_path: Path) -> None:
    python = tmp_path / "python"
    python.write_text('#!/bin/sh\ntouch "$HOME/started"\n')
    for name in ("ps", "xdpyinfo", "codex", "browse"):
        (tmp_path / name).write_text("#!/bin/sh\nexit 1\n")
    for stub in tmp_path.iterdir():
        stub.chmod(0o755)
    guarded = {path for path in PROFILES.glob("*.sh") if "/_session.sh" in path.read_text()}
    assert len(guarded) == 12
    guarded.remove(PROFILES / "codex-desktop.sh")  # It looks for the installed app first.
    for path in guarded:
        for display in ({}, {"WAYLAND_DISPLAY": "wayland-0"}):
            result = subprocess.run(
                ["bash", str(path)],
                env={
                    "HOME": str(tmp_path),
                    "PATH": f"{tmp_path}:/usr/bin",
                    "XDG_RUNTIME_DIR": str(tmp_path),
                    "SKY_CUA_COSMIC_HELPER": "/bin/true",
                    "XDG_SESSION_TYPE": "wayland",  # The runner always sets it.
                    **display,
                },
                capture_output=True,
                text=True,
                check=False,
            )
            assert result.returncode == 67, (path.name, display, result.stderr)
            assert "requires a re" in result.stderr
    assert not (tmp_path / "started").exists()


@linux_guest
def test_profiles_that_overlap_keep_their_own_x11_cookie(tmp_path: Path) -> None:
    (tmp_path / "server-auth").touch()
    stubs = {
        "ps": f"echo '/usr/lib/Xorg -nolisten tcp :7 vt1 -auth {tmp_path}/server-auth'",
        "xauth": "echo 'host/unix:7  MIT-MAGIC-COOKIE-1  00'",
        "xdpyinfo": 'test -n "$XAUTHORITY"',
        "python": 'echo "$DISPLAY $XAUTHORITY" >>"$HOME/used"',
    }
    for name, body in stubs.items():
        (tmp_path / name).write_text(f"#!/bin/sh\n{body}\n")
        (tmp_path / name).chmod(0o755)
    env = {"HOME": str(tmp_path), "PATH": f"{tmp_path}:/usr/bin", "XDG_RUNTIME_DIR": str(tmp_path)}
    for profile in ("i3", "targeted-screenshot", "display-screenshot"):
        subprocess.run(["bash", str(PROFILES / f"{profile}.sh")], env=env, check=True)
    used = [line.split() for line in (tmp_path / "used").read_text().splitlines()]
    assert [display for display, _ in used] == [":7"] * 3
    assert len({cookie for _, cookie in used}) == 3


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
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "custom"))
    release = tmp_path / "custom/release"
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


@pytest.mark.parametrize("layout", ["default", "relative", "external"])
def test_skip_sync_compares_without_modifying_guest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, layout: str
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
    monkeypatch.setattr(build_plugin, "REPO_ROOT", local)
    if layout == "default":
        monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    else:
        target = "out/cargo" if layout == "relative" else str(tmp_path / "custom")
        monkeypatch.setenv("CARGO_TARGET_DIR", target)
        stale = local / "target/release/sky-cua-client"
        stale.parent.mkdir(parents=True)
        stale.write_text("stale")
    client = build_plugin.release_client_binary_path()
    client.parent.mkdir(parents=True, exist_ok=True)
    for package in vm.RUNTIME_PACKAGES:
        (client.parent / package).write_text("current")
    vm.stamp_path_for(client).write_text("current stamp")
    (remote / "target/release").mkdir(parents=True)
    original = vm.checkout_transfers

    def local_rsync(
        target: str, port: int, ssh: list[str], path: Path, *, verify: bool
    ) -> list[list[str]]:
        commands = original(target, port, ssh, path, verify=verify)
        for command in commands:
            assert ("--dry-run" in command) == verify
            assert command[-1].startswith(f"guest:{remote}/")
            command[-1] = command[-1].removeprefix("guest:")
        return commands

    monkeypatch.setattr(vm, "checkout_transfers", local_rsync)
    for command in local_rsync("guest", 22, [], remote, verify=False):
        subprocess.run(command, check=True)
    installed = remote / "target/release/sky-cua-client"
    assert installed.read_text() == "current"
    assert vm.stamp_path_for(installed).read_text() == "current stamp"
    assert not (remote / "out/cargo").exists()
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
    (remote / "runner").write_text("aa")
    installed.write_text("changed")
    with pytest.raises(SystemExit, match="--skip-sync"):
        vm.verify_checkout("guest", 22, [], remote)
    assert installed.read_text() == "changed"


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
