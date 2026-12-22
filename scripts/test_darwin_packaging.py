"""Desktop and native Node Apple Silicon packaging, exercised without a macOS host."""

from __future__ import annotations

import json
import os
import plistlib
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
from collections.abc import Sequence
from pathlib import Path

import pytest

import _install_shared
import _plugin_bundle as bundle
import build_plugin
import install_mcp_server
import install_plugin
import package_runtime_artifact
import standalone_release as standalone
from _cua_fixture import write_cua_node

DARWIN = "darwin-arm64"
NAMES = ("sky-cua-client", "sky-cua-service", "sky-cua-overlay-host")


@pytest.mark.parametrize(
    ("system", "machine", "expected"),
    [
        ("linux", "x86_64", "linux-x64"),
        ("linux", "aarch64", "linux-arm64"),
        ("win32", "AMD64", "windows-x64"),
        ("darwin", "arm64", DARWIN),
        ("darwin", "aarch64", DARWIN),
        ("darwin", "x86_64", None),
        ("win32", "arm64", None),
        ("linux", "riscv64", None),
        ("freebsd", "amd64", None),
    ],
)
def test_platform(
    monkeypatch: pytest.MonkeyPatch, system: str, machine: str, expected: str | None
) -> None:
    monkeypatch.setattr(sys, "platform", system)
    monkeypatch.setattr(bundle.platform, "machine", lambda: machine)
    if expected is None:
        with pytest.raises(RuntimeError, match=f"{system}/{machine}"):
            bundle.current_runtime_platform()
    else:
        assert bundle.current_runtime_platform() == expected


@pytest.mark.skipif(os.name == "nt", reason="POSIX entrypoints")
@pytest.mark.parametrize("name", NAMES)
@pytest.mark.parametrize(
    ("system", "machine", "platform_id"),
    [
        ("Darwin", "arm64", DARWIN),
        ("Linux", "amd64", "linux-x64"),
        ("Linux", "aarch64", "linux-arm64"),
        ("Darwin", "x86_64", None),
    ],
)
def test_wrapper(
    tmp_path: Path, name: str, system: str, machine: str, platform_id: str | None
) -> None:
    root = tmp_path / "plugin root"
    wrapper = root / "bin" / name
    wrapper.parent.mkdir(parents=True)
    shutil.copy2(bundle.REPO_ROOT / "bin" / name, wrapper)
    link = tmp_path / "launcher"
    link.symlink_to(wrapper.relative_to(tmp_path))
    uname = tmp_path / "uname"
    uname.write_text(f'#!/bin/sh\ncase "$1" in -m) echo {machine};; -s) echo {system};; esac\n')
    uname.chmod(0o755)
    env = {"PATH": f"{tmp_path}:/usr/bin:/bin"}
    fallback = root / "target/release" / name
    fallback.parent.mkdir(parents=True)
    fallback.write_text("#!/bin/sh\necho stale\n")
    fallback.chmod(0o755)
    missing = subprocess.run([link], env=env, capture_output=True, text=True)
    assert missing.returncode == 127
    if not platform_id:
        assert f"{system}/{machine}" in missing.stderr
        return
    assert platform_id in missing.stderr
    runtime = wrapper.parent / "runtimes" / platform_id / name
    runtime.parent.mkdir(parents=True)
    if platform_id == DARWIN and name == "sky-cua-service":
        runtime = runtime.with_name("sky-cua-client")
        service = runtime.parent / bundle.DARWIN_SERVICE
        service.parent.mkdir(parents=True)
        assert subprocess.run([link, "doctor"], env=env).returncode == 127
        service.write_text('#!/bin/sh\necho "$0" "$1"\n')
        service.chmod(0o755)
        assert (
            subprocess.check_output([link, "setup-browse"], env=env, text=True).strip()
            == f"{service} setup-browse"
        )
        runtime.write_text('#!/bin/sh\necho "$0" "$1"\n')
        runtime.chmod(0o755)
        assert (
            subprocess.check_output([link, "doctor"], env=env, text=True).strip()
            == f"{runtime} doctor"
        )
        return
    runtime.write_text('#!/bin/sh\necho "$0" "$1"\n')
    runtime.chmod(0o755)
    assert subprocess.check_output([link, "a b"], env=env, text=True).strip() == f"{runtime} a b"


@pytest.fixture
def desktop_core(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    return make_desktop_core(tmp_path, monkeypatch)


def configure_darwin(monkeypatch: pytest.MonkeyPatch) -> None:
    def fake_codesign(*args: str | Path) -> None:
        app = Path(args[-1])
        assert app.name == bundle.DARWIN_APP.name
        if "--sign" in args:
            seal = app.parent / bundle.DARWIN_APP_METADATA[1]
            seal.parent.mkdir(exist_ok=True)
            seal.write_bytes(b"fixture seal")
        else:
            assert "--verify" in args and "--strict" in args

    def fake_codesign_capture(*args: str | Path) -> subprocess.CompletedProcess[str]:
        app = Path(args[-1])
        info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        identifier = info["CFBundleIdentifier"]
        if "-dr-" in args:
            if identifier == bundle.DARWIN_ID:
                dr = (
                    f'designated => identifier "{identifier}" and anchor apple generic and '
                    'certificate leaf[subject.OU] = "TEAM123456"'
                )
            else:
                dr = f'designated => identifier "{identifier}" and cdhash H"deadbeef"'
            return subprocess.CompletedProcess(
                ["/usr/bin/codesign", *args], 0, stdout=dr + "\n", stderr=""
            )
        return subprocess.CompletedProcess(["/usr/bin/codesign", *args], 0, stdout="", stderr="")

    monkeypatch.delenv("SKY_CUA_MACOS_SIGNING_IDENTITY", raising=False)
    monkeypatch.delenv("SKY_CUA_MACOS_SIGNING_KEYCHAIN", raising=False)
    monkeypatch.delenv("SKY_CUA_MACOS_SIGNING_TEAM", raising=False)
    monkeypatch.delenv("SKY_CUA_ALLOW_SIGNING_IDENTITY_CHANGE", raising=False)
    monkeypatch.setattr(bundle, "_codesign", fake_codesign)
    monkeypatch.setattr(bundle, "_codesign_capture", fake_codesign_capture)
    monkeypatch.setattr(bundle, "_find_darwin_signing_identities", lambda _keychain=None: "")
    monkeypatch.setattr(sys, "platform", "darwin")
    monkeypatch.setattr(bundle.platform, "machine", lambda: "arm64")


def make_desktop_core(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    configure_darwin(monkeypatch)
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "target"))
    release = tmp_path / "target/release"
    release.mkdir(parents=True)
    for name in NAMES:
        # Thin arm64 mach_header_64, followed by distinct synthetic bytes.
        (release / name).write_bytes(
            struct.pack("<8I", 0xFEEDFACF, 0x0100000C, 0, 2, 0, 0, 0, 0) + name.encode()
        )
    client = tmp_path / "browser-client.mjs"
    client.write_text("export function setupBrowserRuntime() {}")
    monkeypatch.setattr(build_plugin, "build_canonical_browser_client", lambda: client)
    core = tmp_path / "plugin"
    build_plugin.stage_bundle(core)
    return core


def test_desktop_build_and_reinstall(
    desktop_core: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(standalone, "REPO_ROOT", tmp_path)
    for folder in ("scripts", "resources"):
        (tmp_path / folder).symlink_to(bundle.REPO_ROOT / folder)
    shutil.copy2(bundle.REPO_ROOT / "install.py", tmp_path / "install.py")
    assert bundle.runtime_binary_names() == list(NAMES)
    assert not (desktop_core / "resources/plugins/openai-bundled").exists()
    assert not (desktop_core / "resources/chrome-extension").exists()
    assert {path.name for path in (desktop_core / "bin").iterdir()} == {"runtimes", *NAMES}
    runtime = desktop_core / "bin/runtimes" / DARWIN
    assert {p.name for p in runtime.iterdir()} == {
        "sky-cua-client",
        "sky-cua-overlay-host",
        bundle.DARWIN_APP.name,
    }
    info = plistlib.loads((runtime / bundle.DARWIN_APP_METADATA[0]).read_bytes())
    assert info["CFBundleIdentifier"] == bundle.DARWIN_ID + ".local"
    assert info["CFBundleExecutable"] == "sky-cua-service"

    def build(command: Sequence[str]) -> None:
        if command[0] == "bun":
            assert "--frozen-lockfile" in command
            return
        if Path(command[1]).name == "assemble_cua_node.py":
            assert command[command.index("--target") + 1] == DARWIN
            component = Path(command[command.index("--output-root") + 1])
            assert component.name == "cua-node-darwin-arm64"
            write_cua_node(component, DARWIN)
            return
        assert Path(command[1]).name == "build_plugin.py"
        assert "--portable-x86-64-v3" not in command
        if "--binaries-only" in command:
            return
        assert "--stage-only" in command
        shutil.copytree(desktop_core, command[command.index("--dist-root") + 1])

    payload, archive = standalone.build_payload(
        tmp_path / "dist",
        create_archive=True,
        portable_x86_64_v3=True,
        runner=build,
        stage_companion=lambda: pytest.fail("unexpected Android build"),
    )
    assert archive and archive.name == "sky-cua-darwin-arm64.tar.gz"
    with tarfile.open(archive) as tar:
        tar.extractall(tmp_path / "extracted", filter="data")
    extracted = tmp_path / "extracted" / payload.name
    manifest = json.loads((extracted / "RELEASE.json").read_text())
    assert manifest["target"] == DARWIN
    assert not list(extracted.rglob("sky-cua-chrome-host"))
    assert not list(extracted.rglob("NativeMessagingHosts"))
    assert not (extracted / "browser/extension").exists()
    assert not (extracted / "resources/chrome-extension").exists()
    assert set(manifest["paths"].values()) == {
        "skills",
        "browser/browser-client.mjs",
        "bin/node",
        "bin/node_repl",
        *(f"bin/{name}" for name in NAMES),
    }
    assert (extracted / "bin/node").is_file()
    assert {path.name for path in (extracted / "browser").iterdir()} == {"browser-client.mjs"}
    assert (extracted / "skills/browser-use/SKILL.md").is_file()
    home = tmp_path / "home"
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "data")}
    installed = home / ".local/share/sky-cua"
    service_path = bundle.runtime_binary_path(DARWIN, "sky-cua-service")
    os.utime(extracted / service_path, (1, 1))
    for attempt in range(2):
        report = standalone.install_payload(extracted, home=home, env=env)
        assert report["launchers"] == [
            str(home / ".local/bin" / name) for name in (*NAMES, "node_repl")
        ]
        assert (home / ".local/bin/node_repl").resolve() == (installed / "bin/node_repl").resolve()
        assert not (home / ".local/bin/node").exists()
        for name in NAMES:
            assert (home / ".local/bin" / name).resolve() == (installed / "bin" / name).resolve()
            relative = bundle.runtime_binary_path(DARWIN, name)
            assert (installed / relative).read_bytes() == (desktop_core / relative).read_bytes()
            assert (installed / relative).stat().st_mode & stat.S_IXUSR
        service = installed / service_path
        assert service.stat().st_mtime_ns > 1_000_000_000
        if attempt == 0:
            service.write_bytes(b"old service")
            # The original Darwin desktop archive predated the browser skill.
            shutil.rmtree(installed / "skills/browser-use")
    assert not (home / ".config").exists()


@pytest.mark.parametrize(
    "damage",
    [
        "missing",
        "linux",
        "intel",
        "swapped",
        "target",
        "wrapper",
        "identity",
        "seal",
        "node",
        "host",
        "desktop-skill",
        "facade",
    ],
)
def test_failed_upgrade_keeps_installed_runtime(
    desktop_core: Path, tmp_path: Path, damage: str
) -> None:
    payload = tmp_path / "payload"
    standalone.assemble_payload(
        payload,
        core_root=desktop_core,
        cua_node_root=write_cua_node(tmp_path / "component", DARWIN),
    )
    home = tmp_path / "home"
    standalone.install_payload(payload, home=home, env={})
    relative = bundle.runtime_binary_path(DARWIN, "sky-cua-service")
    service = payload / relative
    original = service.read_bytes()
    if damage == "node":
        (payload / "bin/node").write_bytes(b"intel")
    elif damage == "host":
        (payload / "lib/node_repl/cli.js").unlink()
    elif damage == "desktop-skill":
        (payload / "skills/computer-use/SKILL.md").write_text("stale")
    elif damage == "facade":
        (payload / "lib/node_modules/@heliasar/sky-cua/dist/index.js").unlink()
    elif damage == "missing":
        service.unlink()
    elif damage == "linux":
        service.write_bytes(b"\x7fELF" + original[4:])
    elif damage == "intel":
        service.write_bytes(original[:4] + struct.pack("<I", 0x01000007) + original[8:])
    elif damage == "swapped":
        shutil.copy2(payload / bundle.runtime_binary_path(DARWIN, "sky-cua-client"), service)
    elif damage == "identity":
        plist = payload / bundle.DARWIN_METADATA[0]
        plist.write_bytes(plist.read_bytes().replace(b".local", b".different"))
    elif damage == "seal":
        (payload / bundle.DARWIN_METADATA[1]).write_bytes(b"changed")
    elif damage == "target":
        path = payload / "RELEASE.json"
        path.write_text(path.read_text().replace(DARWIN, "linux-x64-glibc"))
    else:
        (payload / "bin/sky-cua-client").chmod(0o644)
    with pytest.raises((FileNotFoundError, ValueError), match=r"sky-cua|darwin-arm64"):
        standalone.install_payload(payload, home=home, env={})
    assert (home / ".local/share/sky-cua" / relative).read_bytes() == original


def test_plugin_and_mcp_preflight_before_replace(desktop_core: Path, tmp_path: Path) -> None:
    plugin, mcp = tmp_path / "installed", tmp_path / "mcp"
    install_plugin.install_bundle(desktop_core, plugin, symlink=False)
    client = install_mcp_server.install_bundle_binaries(desktop_core, mcp)
    assert client == mcp / "bin/sky-cua-client"
    runtime = Path("bin/runtimes") / DARWIN
    for name in NAMES:
        relative = bundle.runtime_binary_path(DARWIN, name).relative_to(runtime)
        assert (plugin / runtime / relative).read_bytes() == (mcp / "bin" / relative).read_bytes()
    for relative in bundle.DARWIN_APP_METADATA:
        assert (plugin / runtime / relative).read_bytes() == (mcp / "bin" / relative).read_bytes()
    (desktop_core / runtime / "sky-cua-client").write_bytes(b"bad")
    with pytest.raises(ValueError, match="Mach-O"):
        install_plugin.install_bundle(desktop_core, plugin, symlink=False)
    (desktop_core / runtime / "sky-cua-client").write_bytes(
        (plugin / runtime / bundle.DARWIN_SERVICE).read_bytes()
    )
    (desktop_core / runtime / "sky-cua-overlay-host").unlink()
    with pytest.raises(FileNotFoundError, match="overlay-host"):
        install_plugin.install_bundle(desktop_core, plugin, symlink=False)
    with pytest.raises(FileNotFoundError, match="overlay-host"):
        install_mcp_server.install_bundle_binaries(desktop_core, mcp)
    assert client.read_bytes() == (plugin / runtime / "sky-cua-client").read_bytes()
    assert client.read_bytes().endswith(b"sky-cua-client")


@pytest.mark.skipif(os.name == "nt", reason="POSIX symlinks")
def test_mcp_service_link_uses_launch_services_wrapper(desktop_core: Path, tmp_path: Path) -> None:
    target, links = tmp_path / "mcp", tmp_path / "links"
    install_mcp_server.install_bundle_binaries(desktop_core, target)
    install_mcp_server.link_current_platform_binaries(target, links)
    assert (links / "sky-cua-service").resolve() == target / "bin/sky-cua-service"


def test_mcp_missing_wrapper_preserves_installation(desktop_core: Path, tmp_path: Path) -> None:
    target = tmp_path / "mcp"
    client = install_mcp_server.install_bundle_binaries(desktop_core, target)
    service = client.parent / bundle.DARWIN_SERVICE
    client.write_bytes(b"existing client")
    service.write_bytes(b"existing service")
    (desktop_core / "bin/sky-cua-service").unlink()
    with pytest.raises(FileNotFoundError, match="sky-cua-service"):
        install_mcp_server.install_bundle_binaries(desktop_core, target)
    assert client.read_bytes() == b"existing client"
    assert service.read_bytes() == b"existing service"


def test_optional_darwin_artifact_merges_as_a_complete_set(
    desktop_core: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(package_runtime_artifact, "REPO_ROOT", tmp_path)
    artifacts = tmp_path / "artifacts"
    staged = package_runtime_artifact.package_runtime_artifact(DARWIN, artifacts)
    for platform_id in bundle.REQUIRED_RUNTIME_PLATFORMS:
        (artifacts / platform_id).mkdir()
        for relative in bundle.platform_runtime_binary_paths(platform_id):
            (artifacts / platform_id / relative.name).write_text("foreign")
    merged = tmp_path / "merged"
    bundle.merge_runtime_artifacts(merged, artifacts)
    for relative in bundle.platform_runtime_binary_paths(DARWIN):
        assert (merged / relative).read_bytes() == (desktop_core / relative).read_bytes()
    (staged / bundle.DARWIN_SERVICE).unlink()
    with pytest.raises(FileNotFoundError, match="sky-cua-service"):
        bundle.merge_runtime_artifacts(merged, artifacts)


def test_release_signing_is_explicit_and_never_falls_back(
    desktop_core: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    runtime = desktop_core / "bin/runtimes" / DARWIN
    calls: list[tuple[str | Path, ...]] = []

    def record(*args: str | Path) -> None:
        calls.append(args)

    monkeypatch.setattr(bundle, "_codesign", record)
    monkeypatch.setenv("SKY_CUA_MACOS_SIGNING_IDENTITY", "")
    with pytest.raises(ValueError, match="fingerprint"):
        bundle.sign_darwin_service(runtime)
    assert not calls
    monkeypatch.setenv("SKY_CUA_MACOS_SIGNING_IDENTITY", "a" * 40)
    monkeypatch.setenv("SKY_CUA_MACOS_SIGNING_KEYCHAIN", "/tmp/signing.keychain-db")
    monkeypatch.setenv("SKY_CUA_MACOS_SIGNING_TEAM", "AB12CD34EF")
    bundle.sign_darwin_service(runtime)
    sign, verify = calls
    assert "A" * 40 in sign and "--timestamp" in sign
    assert "--keychain" in sign and "/tmp/signing.keychain-db" in sign
    assert "and anchor apple generic" in str(verify)
    assert "100.6.1.13" in str(verify) and "100.6.1.12" in str(verify)
    assert 'subject.OU] = "AB12CD34EF"' in str(verify)
    assert bundle.DARWIN_ID == "com.heliasar.sky-cua.service"
    assert bundle.DARWIN_LOCAL_ID == "com.heliasar.sky-cua.service.local"
    assert (
        plistlib.loads((runtime / bundle.DARWIN_APP_METADATA[0]).read_bytes())["CFBundleIdentifier"]
        == bundle.DARWIN_ID
    )

    # A cdhash designated requirement on the persistent bundle ID must be rejected.
    monkeypatch.setattr(
        bundle,
        "_codesign_capture",
        lambda *args: subprocess.CompletedProcess(
            ["/usr/bin/codesign", *args],
            0,
            stdout=f'designated => identifier "{bundle.DARWIN_ID}" and cdhash H"00"\n',
            stderr="",
        ),
    )
    with pytest.raises(ValueError, match="cdhash"):
        bundle.verify_darwin_service(runtime)


def test_signing_auto_discovery_prefers_developer_id_and_refuses_ambiguity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    configure_darwin(monkeypatch)
    dev_id = "1" * 40
    apple_dev = "2" * 40
    other_apple_dev = "3" * 40

    monkeypatch.setattr(
        bundle,
        "_find_darwin_signing_identities",
        lambda _kc=None: (
            f'  1) {apple_dev} "Apple Development: user@example.com (TEAM1)"\n'
            f'  2) {dev_id} "Developer ID Application: Example Corp (TEAM1)"\n'
            "     2 valid identities found\n"
        ),
    )
    assert bundle.resolve_darwin_signing_identity({}) == (dev_id, None)

    monkeypatch.setattr(
        bundle,
        "_find_darwin_signing_identities",
        lambda _kc=None: (
            f'  1) {apple_dev} "Apple Development: user@example.com (TEAM1)"\n'
            f'  2) {apple_dev} "Apple Development: user@example.com (TEAM1)"\n'
        ),
    )
    assert bundle.resolve_darwin_signing_identity({}) == (apple_dev, None)
    assert bundle.resolve_darwin_signing_identity({"SKY_CUA_MACOS_SIGNING_IDENTITY": "-"}) == (
        "-",
        None,
    )

    monkeypatch.setattr(
        bundle,
        "_find_darwin_signing_identities",
        lambda _kc=None: (
            f'  1) {apple_dev} "Apple Development: user@example.com (TEAM1)"\n'
            f'  2) {other_apple_dev} "Apple Development: other@example.com (TEAM2)"\n'
        ),
    )
    with pytest.raises(ValueError, match="multiple Apple Development"):
        bundle.resolve_darwin_signing_identity({})

    # Explicit keychain with no valid identity must fail closed rather than falling back to '-'.
    monkeypatch.setattr(bundle, "_find_darwin_signing_identities", lambda _kc=None: "")
    with pytest.raises(ValueError, match="SKY_CUA_MACOS_SIGNING_KEYCHAIN"):
        bundle.resolve_darwin_signing_identity(
            {"SKY_CUA_MACOS_SIGNING_KEYCHAIN": "/tmp/empty.keychain-db"}
        )

    # Pinning SKY_CUA_MACOS_SIGNING_TEAM must reject ad-hoc .local bundles and invalid team IDs.
    with pytest.raises(ValueError, match="refusing ad-hoc local bundle"):
        bundle.darwin_service_requirement(
            bundle.DARWIN_LOCAL_ID, env={"SKY_CUA_MACOS_SIGNING_TEAM": "AB12CD34EF"}
        )
    with pytest.raises(ValueError, match="10-character Apple Team ID"):
        bundle.darwin_service_requirement(
            bundle.DARWIN_LOCAL_ID, env={"SKY_CUA_MACOS_SIGNING_TEAM": "bad"}
        )


def test_the_same_app_keeps_its_first_certificate_signature(
    desktop_core: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    signatures = []

    def codesign(*args: str | Path) -> None:
        if "--sign" in args:
            signatures.append(args)
            seal = Path(args[-1]) / "Contents/_CodeSignature/CodeResources"
            seal.parent.mkdir(exist_ok=True)
            seal.write_text(f"signed at {len(signatures)}")

    def build(name: str, identity: str, code: bytes = b"") -> str:
        runtime = tmp_path / name
        shutil.copytree(desktop_core / "bin/runtimes" / DARWIN, runtime)
        service = runtime / bundle.DARWIN_SERVICE
        service.write_bytes(service.read_bytes() + code)
        env = {"SKY_CUA_MACOS_SIGNING_IDENTITY": identity}
        bundle.sign_darwin_service(runtime, env=env, signed=tmp_path / "signed")
        assert os.access(service, os.X_OK) and service.read_bytes().endswith(code)
        return (runtime / bundle.DARWIN_APP_METADATA[1]).read_text()

    monkeypatch.setattr(bundle, "_codesign", codesign)
    monkeypatch.setattr(bundle, "darwin_designated_requirement", lambda _: "identifier")
    assert build("candidate", "a" * 40) == "signed at 1"
    assert build("release", "a" * 40) == "signed at 1"
    assert build("changed", "a" * 40, b"new code") == "signed at 2"
    assert build("renewed", "b" * 40) == "signed at 3"
    assert build("ad-hoc", "-") == "signed at 4" and build("ad-hoc-2", "-") == "signed at 5"

    entries = sorted((tmp_path / "signed").glob("*/*"), key=lambda path: path.stat().st_ctime)
    assert len(entries) == 3
    shutil.rmtree(entries[0])
    shutil.copytree(entries[1], entries[0])
    with pytest.raises(ValueError, match="kept service app changed"):
        build("substituted", "a" * 40)


def test_signed_install_rejects_downgrade_or_different_signing_identity(
    desktop_core: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    signed_a = tmp_path / "payload-a"
    signed_b = tmp_path / "payload-b"
    signed_other = tmp_path / "payload-other"
    adhoc_local = tmp_path / "payload-local"

    def make_payload(dest: Path, *, signing_id: str, binary_tag: bytes) -> Path:
        core = tmp_path / f"core-{dest.name}"
        shutil.copytree(desktop_core, core)
        runtime = core / "bin/runtimes" / DARWIN
        svc = runtime / bundle.DARWIN_SERVICE
        svc.write_bytes(svc.read_bytes() + binary_tag)
        monkeypatch.setenv("SKY_CUA_MACOS_SIGNING_IDENTITY", signing_id)
        bundle.sign_darwin_service(runtime)
        standalone.assemble_payload(
            dest,
            core_root=core,
            cua_node_root=write_cua_node(tmp_path / f"node-{dest.name}", DARWIN),
        )
        return dest

    make_payload(signed_a, signing_id="a" * 40, binary_tag=b"-build-a")
    make_payload(signed_b, signing_id="a" * 40, binary_tag=b"-build-b")
    make_payload(signed_other, signing_id="b" * 40, binary_tag=b"-build-other")
    make_payload(adhoc_local, signing_id="-", binary_tag=b"-build-local")

    def fake_capture(*args: str | Path) -> subprocess.CompletedProcess[str]:
        app = Path(args[-1])
        info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        identifier = info["CFBundleIdentifier"]
        svc_bytes = (app / "Contents/MacOS/sky-cua-service").read_bytes()
        if identifier == bundle.DARWIN_LOCAL_ID:
            dr = f'designated => identifier "{identifier}" and cdhash H"local"'
        elif b"-build-other" in svc_bytes:
            dr = f'designated => identifier "{identifier}" and certificate leaf[subject.OU] = "OTHER99999"'
        else:
            dr = f'designated => identifier "{identifier}" and certificate leaf[subject.OU] = "TEAM123456"'
        return subprocess.CompletedProcess(
            ["/usr/bin/codesign", *args], 0, stdout=dr + "\n", stderr=""
        )

    monkeypatch.setattr(bundle, "_codesign_capture", fake_capture)
    home = tmp_path / "home"
    service_rel = bundle.runtime_binary_path(DARWIN, "sky-cua-service")

    # Ad-hoc local -> signed A migration is allowed.
    standalone.install_payload(adhoc_local, home=home, env={})
    standalone.install_payload(signed_a, home=home, env={})
    assert (home / ".local/share/sky-cua" / service_rel).read_bytes().endswith(b"-build-a")

    # Signed A -> signed B (same designated requirement) succeeds.
    standalone.install_payload(signed_b, home=home, env={})
    assert (home / ".local/share/sky-cua" / service_rel).read_bytes().endswith(b"-build-b")

    # Signed B -> ad-hoc local is refused and preserves installed B.
    with pytest.raises(ValueError, match="refusing to replace signed sky-cua service"):
        standalone.install_payload(adhoc_local, home=home, env={})
    assert (home / ".local/share/sky-cua" / service_rel).read_bytes().endswith(b"-build-b")

    # Signed B -> different team/signer is refused and preserves installed B.
    with pytest.raises(ValueError, match="different signing identity"):
        standalone.install_payload(signed_other, home=home, env={})
    assert (home / ".local/share/sky-cua" / service_rel).read_bytes().endswith(b"-build-b")

    # Explicit override permits intentional identity migration, even if existing Info.plist is corrupt.
    standalone.install_payload(
        signed_other, home=home, env={"SKY_CUA_ALLOW_SIGNING_IDENTITY_CHANGE": "1"}
    )
    assert (home / ".local/share/sky-cua" / service_rel).read_bytes().endswith(b"-build-other")

    corrupt_plist = (
        home / ".local/share/sky-cua/bin/runtimes" / DARWIN / bundle.DARWIN_APP_METADATA[0]
    )
    corrupt_plist.write_bytes(b"not a valid plist")
    standalone.install_payload(
        signed_a, home=home, env={"SKY_CUA_ALLOW_SIGNING_IDENTITY_CHANGE": "1"}
    )
    assert (home / ".local/share/sky-cua" / service_rel).read_bytes().endswith(b"-build-a")


def test_raw_mcp_signs_before_replacing_the_installation(
    desktop_core: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(_install_shared, "REPO_ROOT", tmp_path)
    shutil.copytree(desktop_core / "bin", tmp_path / "bin")
    instructions = tmp_path / "resources/app-instructions"
    instructions.mkdir(parents=True)
    (instructions / "index.json").write_text("{}")
    target = tmp_path / "raw"
    client = install_mcp_server.install_binaries(target)
    assert (target / "resources/app-instructions/index.json").is_file()
    assert (client.parent / bundle.DARWIN_SERVICE).is_file()
    assert (client.parent / "sky-cua-service").read_bytes() == (
        tmp_path / "bin/sky-cua-service"
    ).read_bytes()
    client.write_bytes(b"existing")
    monkeypatch.setenv("SKY_CUA_MACOS_SIGNING_IDENTITY", "invalid")
    with pytest.raises(ValueError, match="fingerprint"):
        install_mcp_server.install_binaries(target)
    assert client.read_bytes() == b"existing"


def test_darwin_requires_matching_component(desktop_core: Path, tmp_path: Path) -> None:
    payload = tmp_path / "payload"
    with pytest.raises(ValueError, match="requires cua-node"):
        standalone.assemble_payload(payload, core_root=desktop_core)
    linux = write_cua_node(tmp_path / "linux", "linux-x64-glibc")
    with pytest.raises(ValueError, match="expected darwin-arm64"):
        standalone.assemble_payload(payload, core_root=desktop_core, cua_node_root=linux)
    manifest = linux / "manifest.json"
    manifest.write_text(manifest.read_text().replace("linux-x64-glibc", DARWIN))
    with pytest.raises(ValueError, match="expected executable cua-node darwin-arm64"):
        standalone.assemble_payload(payload, core_root=desktop_core, cua_node_root=linux)


def test_darwin_rejects_unlisted_native_addon(tmp_path: Path) -> None:
    component = write_cua_node(tmp_path / "component", DARWIN)
    manifest = component / "manifest.json"
    data = json.loads(manifest.read_bytes())
    files = data["checksums"]["files"]
    files[:] = [entry for entry in files if not entry["path"].endswith(".node")]
    manifest.write_text(json.dumps(data))
    with pytest.raises(ValueError, match=r"incompatible cua-node native file: .*addon\.node"):
        standalone._validate_cua_node(component, DARWIN)


def test_upgrade_node_only_preserves_user_files(
    desktop_core: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = tmp_path / "payload"
    standalone.assemble_payload(
        payload,
        core_root=desktop_core,
        cua_node_root=write_cua_node(tmp_path / "component", DARWIN),
    )
    home = tmp_path / "home"
    root = write_cua_node(home / ".local/share/sky-cua", DARWIN)
    launcher = home / ".local/bin/node_repl"
    launcher.parent.mkdir(parents=True)
    launcher.symlink_to(root / "bin/node_repl")
    original = launcher.read_bytes()
    for name in ("computer-use", "browser-use"):
        old = root / "skills" / name / "SKILL.md"
        old.parent.mkdir(parents=True)
        old.write_text("obsolete")
    personal = [
        root / "skills/phone-use/SKILL.md",
        root / "skills/custom/SKILL.md",
        root / "notes",
        home / ".agents/skills/other/SKILL.md",
        home / ".codex/config.toml",
        home / ".config/sky-cua/sky-cua.toml.browse-Brave-Default.json",
    ]
    for file in personal:
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text("preserve")
    for folder in (".codex", ".config/opencode", ".hermes"):
        link = home / folder / "skills/phone-use"
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to(root / "skills/phone-use")
        personal.append(link / "SKILL.md")
    conflict = launcher.parent / "sky-cua-client"
    conflict.write_text("personal")
    with pytest.raises(ValueError, match="unmanaged launcher"):
        standalone.install_payload(payload, home=home, env={})
    assert conflict.read_text() == "personal"
    conflict.unlink()
    conflict.symlink_to(home / "unrelated")
    with pytest.raises(ValueError, match="unmanaged launcher"):
        standalone.install_payload(payload, home=home, env={})
    assert conflict.readlink() == home / "unrelated"
    conflict.unlink()
    with monkeypatch.context() as patch:

        def fail_stamp(_: Path) -> None:
            raise OSError("staging failed")

        patch.setattr(bundle, "mark_darwin_service_installed", fail_stamp)
        with pytest.raises(OSError, match="staging failed"):
            standalone.install_payload(payload, home=home, env={})
    with monkeypatch.context() as patch:
        rename = Path.rename

        def interrupt_swap(source: Path, destination: Path) -> Path:
            result = rename(source, destination)
            if source == root:
                raise KeyboardInterrupt
            return result

        patch.setattr(Path, "rename", interrupt_swap)
        with pytest.raises(KeyboardInterrupt):
            standalone.install_payload(payload, home=home, env={})
    assert launcher.read_bytes() == original
    assert not (root / "RELEASE.json").exists()
    for _ in range(2):
        standalone.install_payload(payload, home=home, env={})
        for file in personal:
            assert file.read_text() == "preserve"
        for name in ("computer-use", "browser-use"):
            skill = home / ".agents/skills" / name / "SKILL.md"
            assert skill.resolve() == root / "skills" / name / "SKILL.md"
            assert skill.read_bytes() == (payload / "skills" / name / "SKILL.md").read_bytes()
        assert "macOS" in (root / "skills/computer-use/SKILL.md").read_text().split("---")[1]
