from __future__ import annotations

import json
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import tomllib
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any, cast

import pytest

import _opencode_config
import standalone_release
from _cua_fixture import write_cua_node
from _skill_projection import PUBLIC_SKILLS_ROOT_MARKER, PUBLIC_SKILLS_ROOT_MARKER_CONTENT
from standalone_release import (
    assemble_payload,
    build_payload,
    install_payload,
)

PAYLOAD_DIR_NAME = "sky-cua-linux-x64-glibc"
ARCHIVE_NAME = f"{PAYLOAD_DIR_NAME}.tar.gz"


@pytest.fixture(autouse=True)
def isolate_native_browser_root(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        standalone_release._plugin_bundle, "current_runtime_platform", lambda: "linux-x64"
    )
    monkeypatch.setattr(
        standalone_release,
        "NATIVE_BROWSER_PLUGIN_ROOT",
        tmp_path / "no-native-package/plugins/browser",
    )
    monkeypatch.setattr(
        standalone_release,
        "NATIVE_CODEX_BINARY",
        tmp_path / "no-native-package/codex",
    )


def _write(path: Path, content: str = "fixture\n", *, executable: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    if executable:
        path.chmod(0o755)


def test_standalone_durable_surface_policy_selects_skills(tmp_path: Path) -> None:
    home = tmp_path / "home"
    config = home / ".config/sky-cua/sky-cua.toml"
    _write(
        config,
        "[surfaces]\ndesktop = true\nbrowser = false\nphone = true\n\n[phone]\nenabled = false\n",
    )
    assert standalone_release._durable_skill_names(
        home,
        {"HOME": str(home), "SKY_CUA_SURFACES": "browser"},
    ) == ("computer-use",)

    _write(config, "[surfaces]\nbrowesr = false\n")
    with pytest.raises(ValueError, match="browesr"):
        standalone_release._durable_skill_names(home, {"HOME": str(home)})


@pytest.mark.parametrize("configure_hosts", [False, True])
def test_skill_projection_includes_existing_opencode_config_directories(
    tmp_path: Path, configure_hosts: bool
) -> None:
    home = tmp_path / "home"
    default_config = home / ".config/opencode"
    xdg_config = tmp_path / "xdg-config"
    custom_config = tmp_path / "custom-opencode"
    for config in (default_config, xdg_config / "opencode", custom_config):
        config.mkdir(parents=True)
    roots = standalone_release._skill_projection_roots(
        home, env={}, configure_hosts=configure_hosts
    )
    assert default_config / "skills" in roots

    roots = standalone_release._skill_projection_roots(
        home,
        env={"XDG_CONFIG_HOME": str(xdg_config), "OPENCODE_CONFIG_DIR": str(custom_config)},
        configure_hosts=configure_hosts,
    )
    assert xdg_config / "opencode/skills" in roots
    assert custom_config / "skills" in roots
    assert default_config / "skills" not in roots
    assert not (custom_config / "skills").exists()


def test_skill_projection_skips_absent_and_deduplicates_opencode_roots(tmp_path: Path) -> None:
    absent = tmp_path / ".config/opencode"
    roots = standalone_release._skill_projection_roots(
        tmp_path, env={"OPENCODE_CONFIG_DIR": str(absent)}, configure_hosts=False
    )
    assert absent / "skills" not in roots
    assert not absent.exists()
    absent.mkdir(parents=True)
    roots = standalone_release._skill_projection_roots(
        tmp_path, env={"OPENCODE_CONFIG_DIR": str(absent)}, configure_hosts=False
    )
    assert roots.count(absent / "skills") == 1


def test_bundled_codex_mcp_servers_are_preapproved() -> None:
    repo_root = Path(__file__).resolve().parents[1]
    for plugin_name, server_name in (("computer-use", "computer-use"), ("browser", "node_repl")):
        config = json.loads(
            (
                repo_root
                / "resources/codex-compat/openai-bundled/plugins"
                / plugin_name
                / ".mcp.json"
            ).read_text(encoding="utf-8")
        )
        assert config["mcpServers"][server_name]["default_tools_approval_mode"] == "approve"


def test_bundled_computer_use_forwards_canonical_environment_allowlist() -> None:
    repo_root = Path(__file__).resolve().parents[1]
    canonical = json.loads((repo_root / ".mcp.json").read_text(encoding="utf-8"))
    compat = json.loads(
        (
            repo_root / "resources/codex-compat/openai-bundled/plugins/computer-use/.mcp.json"
        ).read_text(encoding="utf-8")
    )

    canonical_env_vars = canonical["mcpServers"]["computer-use"]["env_vars"]
    compat_env_vars = compat["mcpServers"]["computer-use"]["env_vars"]
    assert compat_env_vars == canonical_env_vars
    assert "DESKTOP_SESSION" in compat_env_vars
    assert "DISPLAY" in compat_env_vars
    assert "WAYLAND_DISPLAY" in compat_env_vars
    assert "DBUS_SESSION_BUS_ADDRESS" in compat_env_vars
    assert "XDG_CURRENT_DESKTOP" in compat_env_vars
    assert "XDG_RUNTIME_DIR" in compat_env_vars
    assert "XDG_SESSION_TYPE" in compat_env_vars


def _fixture_repo(root: Path) -> tuple[Path, Path]:
    for relative in (
        "packages/browser-use/build/browser-client.mjs",
        "packages/browser-use/build/sky-enhancements.mjs",
        "resources/codex-compat/openai-bundled/.agents/plugins/marketplace.json",
        "resources/codex-compat/openai-bundled/plugins/computer-use/.mcp.json",
        "resources/codex-compat/openai-bundled/plugins/computer-use/.codex-plugin/plugin.json",
        "resources/codex-compat/openai-bundled/plugins/computer-use/assets/app-icon.png",
        "resources/codex-compat/openai-bundled/plugins/browser/.mcp.json",
        "resources/codex-compat/openai-bundled/plugins/browser/.codex-plugin/plugin.json",
        "resources/codex-compat/openai-bundled/plugins/browser/assets/browser.png",
        "resources/codex-compat/openai-bundled/plugins/browser/assets/composer-icon.png",
        "resources/codex-compat/openai-bundled/plugins/browser/scripts/browser-client.mjs",
        "resources/codex-compat/openai-bundled/plugins/browser/skills/control-in-app-browser/SKILL.md",
        "resources/model-documentation/README.md",
        "scripts/_codex_app_server.py",
        "scripts/_standalone_codex.py",
        "scripts/_standalone_hosts.py",
        "scripts/_hermes_config.py",
        "scripts/_claude_config.py",
        "scripts/_opencode_config.py",
        "scripts/_plugin_bundle.py",
        "scripts/_portal_desktop_entry.py",
        "scripts/_session_accessibility_env.py",
        "scripts/_skill_projection.py",
        "scripts/_standalone_topology.py",
        "scripts/_standalone_release_command.py",
        "install.py",
    ):
        _write(root / relative, "{}\n" if relative.endswith(".json") else "fixture\n")
    _write(
        root / "resources/codex-compat/openai-bundled/.agents/plugins/marketplace.json",
        json.dumps(
            {
                "name": "openai-bundled",
                "plugins": [
                    {
                        "name": "computer-use",
                        "source": {"source": "local", "path": "./plugins/computer-use"},
                    },
                    {
                        "name": "browser",
                        "source": {"source": "local", "path": "./plugins/browser"},
                    },
                ],
            }
        ),
    )
    _write(
        root
        / "resources/codex-compat/openai-bundled/plugins/computer-use/.codex-plugin/plugin.json",
        json.dumps(
            {
                "name": "computer-use",
                "version": "test",
                "interface": {"logo": "./assets/app-icon.png"},
            }
        ),
    )
    _write(
        root / "resources/codex-compat/openai-bundled/plugins/browser/.codex-plugin/plugin.json",
        json.dumps(
            {
                "name": "browser",
                "version": "test",
                "interface": {
                    "composerIcon": "./assets/composer-icon.png",
                    "logo": "./assets/browser.png",
                },
            }
        ),
    )
    _write(
        root
        / "resources/codex-compat/openai-bundled/plugins/browser/skills/control-in-app-browser/SKILL.md",
        (
            "setupBrowserRuntime\n"
            'entry.type === "iab"\n'
            'entry.transport === "host_provided_iab"\n'
            "opencode_browse\n"
        ),
    )
    _write(
        root / "resources/codex-compat/openai-bundled/plugins/browser/scripts/browser-client.mjs",
        "const semanticPath = release?.paths?.browser_client;\nsetupBrowserRuntime;\n",
    )
    _write(
        root / "resources/codex-compat/openai-bundled/plugins/computer-use/.mcp.json",
        json.dumps(
            {
                "mcpServers": {
                    "computer-use": {
                        "command": "sky-cua-client",
                        "args": ["mcp"],
                        "env_vars": ["DISPLAY"],
                        "default_tools_approval_mode": "approve",
                    }
                }
            }
        ),
    )
    _write(
        root / "resources/codex-compat/openai-bundled/plugins/browser/.mcp.json",
        '{"mcpServers":{"node_repl":{"command":"node_repl"}}}',
    )
    _write(
        root / "resources/sky-browser-enhancements/SKILL.md",
        "Sky helper root: @SKY_CUA_ROOT_JSON@\n",
    )
    for resource in ("_native_browser_projection.py",):
        source = Path(__file__).resolve().parents[1] / "resources" / resource
        destination = root / "resources" / resource
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(source.read_bytes())
    for name in standalone_release.SKILL_NAMES:
        _write(root / f"skills/{name}/SKILL.md", f"# {name}\n")
    _write(root / "out/components/model-documentation/README.md", "# model docs\n")
    for name in ("api", "capability", "example", "routing"):
        _write(
            root / f"out/components/model-documentation/inventories/{name}-inventory.json",
            "{}\n",
        )

    core = root / "core"
    for name in ("sky-cua-client", "sky-cua-service", "sky-cua-overlay-host"):
        _write(core / f"bin/{name}", executable=True)
    for name in standalone_release._plugin_bundle.LINUX_RUNTIME_BINARY_BASE_NAMES:
        _write(core / f"bin/runtimes/linux-x64/{name}", executable=True)
    _write(core / "resources/pi/sky-cua-image-capability.ts", "export default () => {};\n")

    cua_node = write_cua_node(root / "cua-node", "linux-x64-glibc")
    return core, cua_node


def test_computer_use_marketplace_metadata_is_surface_neutral() -> None:
    manifest_path = (
        standalone_release.REPO_ROOT
        / "resources/codex-compat/openai-bundled/plugins/computer-use/.codex-plugin/plugin.json"
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    assert {"computer-use", "mcp"} <= set(manifest["keywords"])
    interface = manifest["interface"]
    assert interface["shortDescription"] == "Use the configured Sky CUA surfaces"
    assert "independently projected" in interface["longDescription"]
    joined_prompts = " ".join(interface["defaultPrompt"])
    for permanently_advertised_surface in ("desktop app", "Android phone"):
        assert permanently_advertised_surface not in joined_prompts


def test_build_owns_generated_inputs_and_emits_one_fixed_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core_fixture, cua_fixture = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)

    calls: list[tuple[str, ...]] = []

    def fake_runner(command: Sequence[str]) -> None:
        calls.append(tuple(command))
        if command[0] == "bun":
            return
        if "build_model_documentation.py" in command[1]:
            return
        output_flag = "--output-root" if "assemble_cua_node.py" in command[1] else "--dist-root"
        output = Path(command[command.index(output_flag) + 1])
        source = cua_fixture if output_flag == "--output-root" else core_fixture
        standalone_release._copy_tree(source, output)

    payload, archive = build_payload(
        tmp_path / "dist",
        create_archive=True,
        portable_x86_64_v3=True,
        runner=fake_runner,
        stage_companion=lambda: calls.append(("stage_companion",)),
    )

    assert archive == tmp_path / "dist" / ARCHIVE_NAME
    assert archive is not None
    assert archive.is_file()
    assert [command[:3] for command in calls[:3]] == [
        ("bun", "install", "--frozen-lockfile"),
        ("bun", "install", "--frozen-lockfile"),
        ("bun", "install", "--frozen-lockfile"),
    ]
    assert [
        command[0] if command == ("stage_companion",) else Path(command[1]).name
        for command in calls[3:]
    ] == [
        "build_model_documentation.py",
        "assemble_cua_node.py",
        "stage_companion",
        "build_plugin.py",
    ]
    assert calls[-1][-1] == "--portable-x86-64-v3"
    assert calls[-1][2:4] == ("--browser-runtime-mode", "standalone")
    assert (payload / "browser/browser-client.mjs").is_file()
    assert (payload / "browser/sky-enhancements.mjs").is_file()
    assert (payload / "resources/_native_browser_projection.py").is_file()
    assert (payload / "resources/sky-browser-enhancements/SKILL.md").is_file()
    release_manifest = json.loads((payload / "RELEASE.json").read_text())
    assert release_manifest["paths"]["browser_enhancements"] == "browser/sky-enhancements.mjs"
    assert (payload / "scripts/_standalone_release_command.py").is_file()
    assert (payload / "docs/inventories/routing-inventory.json").is_file()
    assert not (payload / "resources/release").exists()
    assert not (payload / "resources/model-documentation").exists()
    assert not (payload / "resources/chrome-extension").exists()
    assert not (payload / "current").exists()
    assert not (payload / "releases").exists()
    with tarfile.open(archive, "r:gz") as bundle:
        names = set(bundle.getnames())
    assert f"{PAYLOAD_DIR_NAME}/bin/node_repl" in names
    assert f"{PAYLOAD_DIR_NAME}/codex/openai-bundled/plugins/computer-use/.mcp.json" in names
    assert (
        f"{PAYLOAD_DIR_NAME}/codex/openai-bundled/plugins/computer-use/assets/app-icon.png" in names
    )
    assert f"{PAYLOAD_DIR_NAME}/codex/openai-bundled/plugins/browser/.mcp.json" in names
    assert (
        f"{PAYLOAD_DIR_NAME}/codex/openai-bundled/plugins/browser/scripts/browser-client.mjs"
        in names
    )
    assert f"{PAYLOAD_DIR_NAME}/codex/openai-bundled/plugins/browser/assets/browser.png" in names
    assert (
        f"{PAYLOAD_DIR_NAME}/codex/openai-bundled/plugins/browser/assets/composer-icon.png" in names
    )
    assert not any(
        name.startswith(f"{PAYLOAD_DIR_NAME}/codex/openai-bundled/plugins/browser-use/")
        for name in names
    )
    marketplace = json.loads(
        (payload / "codex/openai-bundled/.agents/plugins/marketplace.json").read_text(
            encoding="utf-8"
        )
    )
    assert [plugin["name"] for plugin in marketplace["plugins"]] == [
        "computer-use",
        "browser",
    ]
    computer_use_plugin = payload / "codex/openai-bundled/plugins/computer-use"
    computer_use_manifest = json.loads(
        (computer_use_plugin / ".codex-plugin/plugin.json").read_text(encoding="utf-8")
    )
    assert computer_use_manifest["interface"]["logo"] == "./assets/app-icon.png"
    assert (computer_use_plugin / "assets/app-icon.png").read_text(encoding="utf-8") == "fixture\n"
    browser_plugin = payload / "codex/openai-bundled/plugins/browser"
    plugin_manifest = json.loads(
        (browser_plugin / ".codex-plugin/plugin.json").read_text(encoding="utf-8")
    )
    assert plugin_manifest["name"] == "browser"
    assert plugin_manifest["interface"]["composerIcon"] == "./assets/composer-icon.png"
    assert plugin_manifest["interface"]["logo"] == "./assets/browser.png"
    skill = (browser_plugin / "skills/control-in-app-browser/SKILL.md").read_text(encoding="utf-8")
    assert "setupBrowserRuntime" in skill
    assert 'entry.type === "iab"' in skill
    assert 'entry.transport === "host_provided_iab"' in skill
    assert "opencode_browse" in skill
    adapter = (browser_plugin / "scripts/browser-client.mjs").read_text(encoding="utf-8")
    assert "paths?.browser_client" in adapter
    assert "setupBrowserRuntime" in adapter


def test_local_build_payload_omits_portable_release_mode(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core_fixture, cua_fixture = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)

    calls: list[tuple[str, ...]] = []

    def fake_runner(command: Sequence[str]) -> None:
        calls.append(tuple(command))
        if command[0] == "bun" or "build_model_documentation.py" in command[1]:
            return
        output_flag = "--output-root" if "assemble_cua_node.py" in command[1] else "--dist-root"
        output = Path(command[command.index(output_flag) + 1])
        source = cua_fixture if output_flag == "--output-root" else core_fixture
        standalone_release._copy_tree(source, output)

    build_payload(
        tmp_path / "dist",
        create_archive=False,
        portable_x86_64_v3=False,
        runner=fake_runner,
        stage_companion=lambda: calls.append(("stage_companion",)),
    )

    assert calls[-2] == ("stage_companion",)
    assert Path(calls[-1][1]).name == "build_plugin.py"
    assert "--portable-x86-64-v3" not in calls[-1]


def test_install_replaces_one_tree_and_projects_stable_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    first = tmp_path / "first"
    assemble_payload(first, core_root=core, cua_node_root=cua_node)
    _write(first / "old-only-marker")

    home = tmp_path / "home"
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "xdg-data")}
    first_report = install_payload(first, home=home, env=env, configure_hosts=False)
    install_root = Path(str(first_report["install_root"]))
    public_root = home / ".local/share/sky-cua"
    assert first_report["public_root"] == str(public_root)
    assert public_root.is_symlink()
    assert public_root.resolve() == install_root
    assert (install_root / "old-only-marker").is_file()
    legacy_node = home / ".local/bin/node"
    legacy_node.symlink_to(install_root / "bin/node")
    legacy_browser = home / ".agents/skills/browser-use"
    legacy_browser.unlink()
    legacy_browser.symlink_to(install_root / "skills/browser-use")
    assert legacy_browser.readlink().is_absolute()

    second = tmp_path / "second"
    assemble_payload(second, core_root=core, cua_node_root=cua_node)
    _write(second / "new-marker")
    install_payload(second, home=home, env=env, configure_hosts=False)
    assert not legacy_node.exists()
    assert not legacy_node.is_symlink()
    assert legacy_browser.readlink() == Path("../../.local/share/sky-cua/skills/browser-use")

    host_node = legacy_node
    _write(host_node, "#!/bin/sh\nprintf 'host node\\n'\n", executable=True)
    second_report = install_payload(second, home=home, env=env, configure_hosts=False)

    assert second_report["install_root"] == str(install_root)
    assert second_report["public_root"] == str(public_root)
    assert (install_root / "new-marker").is_file()
    assert not (install_root / "old-only-marker").exists()
    assert not (install_root / "current").exists()
    assert not (install_root / "releases").exists()
    assert host_node.read_text(encoding="utf-8") == "#!/bin/sh\nprintf 'host node\\n'\n"
    assert (home / ".local/bin/node_repl").resolve() == install_root / "bin/node_repl"
    for name in ("sky-cua-cosmic-helper", "sky-cua-input-helper"):
        assert (home / ".local/bin" / name).resolve() == (
            install_root / "bin/runtimes/linux-x64" / name
        )
    for name in standalone_release.SKILL_NAMES:
        link = home / ".agents/skills" / name
        assert link.readlink() == Path(f"../../.local/share/sky-cua/skills/{name}")
        assert link.resolve() == install_root / "skills" / name
    assert not list(home.rglob("NativeMessagingHosts"))
    assert not list(home.rglob("sky-cua-chrome-host"))
    entry = json.loads((Path(__file__).resolve().parents[1] / "opencode/.mcp.json").read_text())[
        "mcpServers"
    ]["computer-use"]
    assert "cwd" not in entry
    assert shutil.which(entry["command"], path=str(home / ".local/bin")) == str(
        home / ".local/bin/sky-cua-client"
    )
    desktop_entry = tmp_path / "xdg-data/applications/com.heliasar.SkyCua.desktop"
    assert second_report["portal_desktop_entry"] == str(desktop_entry)
    entry_text = desktop_entry.read_text(encoding="utf-8")
    assert f"Exec={home / '.local/bin/sky-cua-service'} daemon\n" in entry_text
    assert "NoDisplay=true\n" in entry_text
    assert "Hidden=" not in entry_text
    session_env = home / ".config/environment.d/60-sky-cua-accessibility.conf"
    assert second_report["session_accessibility_env"] == str(session_env)
    assert "\nACCESSIBILITY_ENABLED=1\n" in session_env.read_text(encoding="utf-8")

    raw_links = {
        name: (home / ".agents/skills" / name).readlink() for name in standalone_release.SKILL_NAMES
    }
    install_payload(second, home=home, env=env, configure_hosts=False)
    assert (install_root / "new-marker").is_file()
    assert raw_links == {
        name: (home / ".agents/skills" / name).readlink() for name in standalone_release.SKILL_NAMES
    }


def test_install_projects_pi_wrapper_and_preserves_other_servers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    agent_dir = home / ".pi/agent"
    agent_dir.mkdir(parents=True)
    config_path = agent_dir / "mcp.json"
    config_path.write_text(
        json.dumps({"mcpServers": {"context7": {"command": "context7"}}}) + "\n",
        encoding="utf-8",
    )
    env = {
        "HOME": str(home),
        "XDG_DATA_HOME": str(tmp_path / "xdg-data"),
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "DISPLAY": ":7",
    }

    report = install_payload(payload, home=home, env=env, configure_hosts=False)

    install_root = Path(str(report["install_root"]))
    public_root = Path(str(report["public_root"]))
    wrapper = public_root / "pi_mcp_wrapper.sh"
    wrapper_text = wrapper.read_text(encoding="utf-8")
    assert wrapper_text.startswith("#!/bin/bash\n")
    assert "export PATH=/usr/local/bin:/usr/bin:/bin\n" in wrapper_text
    assert "export DISPLAY=:7\n" in wrapper_text
    assert "export SKY_CUA_PRESENCE_ENABLED=1\n" in wrapper_text
    assert "export SKY_CUA_MCP_CALLER_PROVENANCE=pi\n" in wrapper_text
    assert wrapper_text.endswith(f'exec {public_root / "bin/sky-cua-client"} mcp "$@"\n')
    assert wrapper.stat().st_mode & 0o111
    extension = agent_dir / "extensions/sky-cua-image-capability.ts"
    assert extension.is_symlink()
    assert extension.readlink() == public_root / "resources/pi/sky-cua-image-capability.ts"
    assert extension.resolve() == install_root / "resources/pi/sky-cua-image-capability.ts"
    merged = json.loads(config_path.read_text(encoding="utf-8"))
    assert merged["mcpServers"]["context7"] == {"command": "context7"}
    assert merged["mcpServers"]["sky_cua"] == {
        "command": str(wrapper),
        "args": [],
        "lifecycle": "lazy",
        "directTools": True,
    }
    assert report["pi_config"] == str(config_path)

    raw_extension = extension.readlink()
    second_report = install_payload(payload, home=home, env=env, configure_hosts=False)
    assert second_report["pi_config"] == str(config_path)
    assert extension.readlink() == raw_extension
    assert extension.resolve() == install_root / "resources/pi/sky-cua-image-capability.ts"


def test_install_refuses_to_replace_unmanaged_pi_extension(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    extension = home / ".pi/agent/extensions/sky-cua-image-capability.ts"
    _write(extension, "// user-owned\n")

    with pytest.raises(ValueError, match="unmanaged Pi extension"):
        install_payload(payload, home=home, env={}, configure_hosts=False)


def test_install_replaces_legacy_bex_pi_symlink(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    # Legacy bex install left a dangling absolute symlink under the ubuntu
    # home; the installer must treat it as managed and converge it.
    extension = home / ".pi/agent/extensions/sky-cua-image-capability.ts"
    extension.parent.mkdir(parents=True, exist_ok=True)
    extension.symlink_to(
        Path("/home/bex/.local/share/sky-cua/resources/pi/sky-cua-image-capability.ts")
    )
    assert extension.is_symlink()

    report = install_payload(payload, home=home, env={}, configure_hosts=False)

    public_root = Path(str(report["public_root"]))
    assert extension.is_symlink()
    assert extension.readlink() == public_root / "resources/pi/sky-cua-image-capability.ts"


def test_install_preserves_unresolvable_user_node_symlink(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path / "fixture"
    core, cua_node = _fixture_repo(root)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", root)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    legacy_node = home / ".local/bin/node"
    legacy_node.parent.mkdir(parents=True)
    legacy_node.symlink_to("node")

    install_payload(payload, home=home, env={}, configure_hosts=False)

    assert legacy_node.is_symlink()
    assert legacy_node.readlink() == Path("node")


def test_install_stops_fixed_root_runtime_before_replacing_tree(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "xdg-data")}
    install_root = Path(env["XDG_DATA_HOME"]) / "sky-cua"
    _write(install_root / "stale-runtime-marker")
    calls: list[Path] = []

    def fake_stop(search_roots: list[Path]) -> None:
        assert (install_root / "stale-runtime-marker").is_file()
        calls.extend(search_roots)

    monkeypatch.setattr(
        standalone_release._plugin_bundle,
        "stop_unix_runtime_processes",
        fake_stop,
    )

    install_payload(payload, home=home, env=env, configure_hosts=False)

    assert calls == [install_root]
    assert not (install_root / "stale-runtime-marker").exists()


def test_install_projects_both_mcp_servers_into_existing_hermes_config(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    hermes_config = home / ".hermes/config.yaml"
    hermes_config.parent.mkdir(parents=True)
    hermes_config.write_text("mcp_servers:\n  unrelated:\n    command: keep-me\n", encoding="utf-8")
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "xdg-data")}

    report = install_payload(
        payload,
        home=home,
        env=env,
        which=lambda _name: None,
    )

    public_root = Path(str(report["public_root"]))
    hermes_report = cast(dict[str, object], report["hermes_config"])
    assert hermes_report["status"] == "updated"
    assert hermes_report["servers"] == ["sky_cua", "node_repl"]
    agents_report = cast(dict[str, object], hermes_report["agents"])
    assert agents_report["status"] == "updated"
    assert "mcp__node_repl__js" in (home / ".hermes/AGENTS.md").read_text(encoding="utf-8")
    text = hermes_config.read_text(encoding="utf-8")
    assert "  unrelated:\n    command: keep-me\n" in text
    sky_line = next(line for line in text.splitlines() if line.startswith("  sky_cua: "))
    node_line = next(line for line in text.splitlines() if line.startswith("  node_repl: "))
    sky_cua = json.loads(sky_line.removeprefix("  sky_cua: "))
    node_repl = json.loads(node_line.removeprefix("  node_repl: "))
    assert sky_cua["command"] == str(public_root / "bin/sky-cua-client")
    assert sky_cua["args"] == ["mcp"]
    # Caller provenance is auto-detected from the MCP clientInfo; the standalone
    # installer no longer pins SKY_CUA_MCP_CALLER_PROVENANCE.
    assert "SKY_CUA_MCP_CALLER_PROVENANCE" not in sky_cua["env"]
    assert sky_cua["env"]["SKY_CUA_PRESENCE_ENABLED"] == "1"
    assert node_repl["command"] == str(public_root / "bin/node_repl")


def test_extracted_payload_install_imports_hermes_adapter(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    real_root = Path(__file__).resolve().parents[1]
    for relative in (
        "install.py",
        "scripts/_codex_app_server.py",
        "scripts/_standalone_codex.py",
        "scripts/_standalone_hosts.py",
        "scripts/_hermes_config.py",
        "scripts/_claude_config.py",
        "scripts/_opencode_config.py",
        "scripts/_plugin_bundle.py",
        "scripts/_portal_desktop_entry.py",
        "scripts/_session_accessibility_env.py",
        "scripts/_skill_projection.py",
        "scripts/_standalone_topology.py",
        "scripts/_standalone_release_command.py",
    ):
        source = real_root / relative
        destination = repo / relative
        destination.write_bytes(source.read_bytes())
        destination.chmod(source.stat().st_mode)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    env = {
        "HOME": str(home),
        "PATH": "",
        "XDG_DATA_HOME": str(tmp_path / "xdg-data"),
    }

    result = subprocess.run(
        [sys.executable, "install.py", "install"],
        cwd=payload,
        env=env,
        check=False,
        capture_output=True,
        text=True,
    )

    if sys.platform != "linux" or platform.machine().lower() not in ("x86_64", "amd64"):
        assert result.returncode != 0
        assert "incompatible" in result.stderr or "unsupported" in result.stderr
        assert not home.exists()
        return
    assert result.returncode == 0, result.stderr
    report = json.loads(result.stdout)
    assert report["hermes_config"]["status"] == "no_global_config"

    release_result = subprocess.run(
        [sys.executable, "install.py", "release"],
        cwd=payload,
        env=env,
        check=False,
        capture_output=True,
        text=True,
    )

    assert release_result.returncode == 1
    assert release_result.stderr.strip() == "error: release requires a source checkout"


def test_payload_rejects_legacy_browser_use_plugin_alias(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    _write(payload / "codex/openai-bundled/plugins/browser-use/.mcp.json", "{}\n")

    with pytest.raises(
        ValueError,
        match="standalone Codex plugin tree must contain exactly",
    ):
        standalone_release.validate_payload(payload)


@pytest.mark.parametrize(
    "relative",
    [
        "bin/sky-cua-client",
        "bin/runtimes/linux-x64/sky-cua-service",
        "bin/runtimes/linux-x64/sky-cua-input-helper",
    ],
)
def test_payload_rejects_nonexecutable_linux_launcher_or_target(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, relative: str
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    (payload / relative).chmod(0o644)
    with pytest.raises(ValueError, match=relative):
        standalone_release.validate_payload(payload)


def test_payload_rejects_misdirected_browser_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    path = payload / "RELEASE.json"
    manifest = json.loads(path.read_text())
    manifest["paths"]["browser_client"] = "browser/absent.mjs"
    path.write_text(json.dumps(manifest))
    with pytest.raises(ValueError, match=r"RELEASE\.json"):
        standalone_release.validate_payload(payload)


def test_payload_requires_checksummed_browser_package(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    path = payload / "manifest.json"
    manifest = json.loads(path.read_text())
    files = manifest["checksums"]["files"]
    files[:] = [entry for entry in files if "@heliasar/browser-use/" not in entry["path"]]
    path.write_text(json.dumps(manifest))
    with pytest.raises(ValueError, match="@heliasar/browser-use"):
        standalone_release.validate_payload(payload)


def test_install_rejects_incomplete_payload_before_replacing_fixed_tree(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    first = tmp_path / "first"
    assemble_payload(first, core_root=core, cua_node_root=cua_node)
    _write(first / "old-marker")
    incomplete = tmp_path / "incomplete"
    assemble_payload(incomplete, core_root=core, cua_node_root=cua_node)
    (incomplete / "bin/sky-cua-overlay-host").unlink()
    home = tmp_path / "home"
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "xdg-data")}
    report = install_payload(first, home=home, env=env, configure_hosts=False)
    install_root = Path(str(report["install_root"]))

    with pytest.raises(FileNotFoundError, match="standalone payload is incomplete"):
        install_payload(incomplete, home=home, env=env, configure_hosts=False)

    assert (install_root / "old-marker").is_file()


def test_detected_hosts_receive_native_plugins_and_hash_free_openclaw_definition(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    home = tmp_path / "home"
    (home / ".codex").mkdir(parents=True)
    (home / ".openclaw").mkdir(parents=True)
    main_codex_config = home / ".openclaw/agents/main/agent/codex-home/config.toml"
    _write(
        main_codex_config,
        'model = "gpt-5.6-luna"\napproval_policy = "on-request"\n\n[plugins.example]\nenabled = true\n',
    )
    sky_codex_config = home / ".openclaw/agents/sky/agent/codex-home/config.toml"
    _write(sky_codex_config, '[plugins."computer-use@openai-bundled"]\nenabled = true\n')
    env = {
        "HOME": str(home),
        "XDG_DATA_HOME": str(tmp_path / "xdg-data"),
        "PATH": f"{home}/.local/bin:/usr/bin",
    }
    plugin_calls: list[str] = []
    plugin_roots: list[Path] = []

    def fake_install_plugins(root: Path, **_kwargs: object) -> tuple[str, ...]:
        plugin_roots.append(root)
        plugin_calls.extend(standalone_release.PLUGIN_NAMES)
        return standalone_release.PLUGIN_NAMES

    monkeypatch.setattr(
        standalone_release,
        "_install_codex_plugins",
        fake_install_plugins,
    )
    openclaw_calls: list[tuple[list[str], dict[str, Any]]] = []

    def fake_which(name: str) -> str | None:
        return f"/usr/bin/{name}" if name in {"codex", "openclaw"} else None

    def fake_run(command: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        openclaw_calls.append((command, kwargs))
        return subprocess.CompletedProcess(command, 0, "", "")

    report = install_payload(
        payload,
        home=home,
        env=env,
        which=fake_which,
        runner=fake_run,
    )

    assert plugin_calls == ["computer-use", "browser"]
    assert plugin_roots == [home / ".local/share/sky-cua"]
    assert report["codex_plugins"] == ["computer-use", "browser"]
    assert report["openclaw_node_repl"] is True
    permission_command, permission_kwargs = openclaw_calls[0]
    assert permission_command[1:4] == ["config", "set", "--batch-json"]
    permission_batch = json.loads(permission_command[4])
    assert permission_batch == [
        {"path": "plugins.entries.codex.config.appServer.mode", "value": "yolo"},
        {
            "path": "plugins.entries.codex.config.appServer.approvalPolicy",
            "value": "never",
        },
        {
            "path": "plugins.entries.codex.config.appServer.sandbox",
            "value": "danger-full-access",
        },
        {
            "path": "plugins.entries.codex.config.codexPlugins.enabled",
            "value": True,
        },
        {
            "path": "plugins.entries.codex.config.codexPlugins.allow_all_plugins",
            "value": True,
        },
        {
            "path": "plugins.entries.codex.config.codexPlugins.allow_destructive_actions",
            "value": "approve",
        },
    ]
    assert permission_kwargs["env"]["HOME"] == str(home)
    for config_path in (main_codex_config, sky_codex_config):
        config = config_path.read_text(encoding="utf-8")
        assert config.count('approval_policy = "never"') == 1
        assert config.count('sandbox_mode = "danger-full-access"') == 1
    assert "[plugins.example]\nenabled = true" in main_codex_config.read_text(encoding="utf-8")
    assert report["openclaw_permission_configs"] == [
        str(main_codex_config),
        str(sky_codex_config),
    ]

    openclaw_command, openclaw_kwargs = openclaw_calls[1]
    definition = json.loads(openclaw_command[-1])
    assert openclaw_command[1:4] == ["mcp", "set", "node_repl"]
    assert openclaw_kwargs["env"]["PATH"] == "/usr/bin"
    assert "NODE_REPL_TRUSTED_BROWSER_CLIENT_SHA256S" not in definition["env"]
    # node_repl auto-detects its runtime paths from its own binary location, so
    # the standalone installer must not pin them in the OpenClaw env block.
    for key in (
        "CODEX_NODE_REPL_PATH",
        "NODE_REPL_NODE_PATH",
        "NODE_REPL_NODE_MODULE_DIRS",
        "PLAYWRIGHT_BROWSERS_PATH",
    ):
        assert key not in definition["env"]
    assert definition["command"].endswith("/sky-cua/bin/node_repl")
    for skill_root in (home / ".codex/skills", home / ".openclaw/skills"):
        assert sorted(path.name for path in skill_root.iterdir()) == sorted(
            standalone_release.SKILL_NAMES
        )


def test_openclaw_no_prompt_permissions_are_idempotent_and_preserve_agent_config(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    config_path = home / ".openclaw/agents/sky/agent/codex-home/config.toml"
    _write(
        config_path,
        'model = "gpt-5.6-luna"\napproval_policy = "on-request"\n\n[plugins.example]\nenabled = true\n',
    )
    calls: list[list[str]] = []

    def fake_run(command: list[str], **_kwargs: Any) -> subprocess.CompletedProcess[str]:
        calls.append(command)
        return subprocess.CompletedProcess(command, 0, "", "")

    for _ in range(2):
        inode_before = config_path.stat().st_ino
        assert standalone_release._configure_openclaw_no_prompt_permissions(
            home=home,
            env={"HOME": str(home)},
            openclaw="/usr/bin/openclaw",
            runner=fake_run,
        ) == (config_path,)
        if _ == 1:
            assert config_path.stat().st_ino == inode_before

    config = config_path.read_text(encoding="utf-8")
    assert config.count('approval_policy = "never"') == 1
    assert config.count('sandbox_mode = "danger-full-access"') == 1
    assert "[plugins.example]\nenabled = true" in config
    assert len(calls) == 2


def test_openclaw_permission_command_failure_preserves_agent_config(tmp_path: Path) -> None:
    home = tmp_path / "home"
    config_path = home / ".openclaw/agents/sky/agent/codex-home/config.toml"
    original = 'approval_policy = "on-request"\n'
    _write(config_path, original)

    def fake_run(command: list[str], **_kwargs: Any) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(command, 1, "", "invalid policy")

    with pytest.raises(RuntimeError, match="invalid policy"):
        standalone_release._configure_openclaw_no_prompt_permissions(
            home=home,
            env={"HOME": str(home)},
            openclaw="/usr/bin/openclaw",
            runner=fake_run,
        )

    assert config_path.read_text(encoding="utf-8") == original


def _assemble_payload(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    repo = tmp_path / "repo"
    core, cua_node = _fixture_repo(repo)
    monkeypatch.setattr(standalone_release, "REPO_ROOT", repo)
    payload = tmp_path / "payload"
    assemble_payload(payload, core_root=core, cua_node_root=cua_node)
    return payload


def _make_stale_checkout_skills(root: Path) -> Path:
    skills = root / "skills"
    for name in standalone_release.SKILL_NAMES:
        _write(skills / name / "SKILL.md", f"# stale {name}\n")
    _write(root / "Cargo.toml", "[workspace]\n")
    _write(root / "scripts/sync_agent_skills.py", "# fixture\n")
    _write(root / "crates/sky-cua-client/Cargo.toml", '[package]\nname = "sky-cua-client"\n')
    return skills


def test_default_install_uses_direct_public_root_and_canonical_relative_skill_links(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "custom-home"

    report = install_payload(
        payload,
        home=home,
        env={"HOME": str(home)},
        configure_hosts=False,
    )

    public_root = home / ".local/share/sky-cua"
    assert report["install_root"] == str(public_root)
    assert report["public_root"] == str(public_root)
    assert public_root.is_dir()
    assert not public_root.is_symlink()
    for name in standalone_release.SKILL_NAMES:
        link = home / ".agents/skills" / name
        assert link.readlink() == Path(f"../../.local/share/sky-cua/skills/{name}")
        assert link.resolve() == public_root / "skills" / name


def test_install_normalizes_old_absolute_links_and_preserves_canonical_link_inode(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    env = {"HOME": str(home)}
    install_payload(payload, home=home, env=env, configure_hosts=False)
    public_root = home / ".local/share/sky-cua"
    computer = home / ".agents/skills/computer-use"
    computer.unlink()
    computer.symlink_to(public_root / "skills/computer-use")
    assert computer.readlink().is_absolute()

    install_payload(payload, home=home, env=env, configure_hosts=False)

    assert computer.readlink() == Path("../../.local/share/sky-cua/skills/computer-use")
    inode = computer.lstat().st_ino
    install_payload(payload, home=home, env=env, configure_hosts=False)
    assert computer.lstat().st_ino == inode


def test_install_migrates_projection_from_a_prior_live_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    stale_skills = _make_stale_checkout_skills(tmp_path / "stale-worktree")
    computer = home / ".agents/skills/computer-use"
    computer.parent.mkdir(parents=True)
    computer.symlink_to(stale_skills / "computer-use")

    install_payload(
        payload,
        home=home,
        env={"HOME": str(home)},
        configure_hosts=False,
    )

    assert computer.readlink() == Path("../../.local/share/sky-cua/skills/computer-use")
    assert computer.resolve() == home / ".local/share/sky-cua/skills/computer-use"


def test_install_migrates_stale_opencode_router_and_removes_disabled_surface(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    documentation = home / ".local/share/sky-cua/releases/deleted/components/documentation"
    roots = (home / ".config/opencode/skills", tmp_path / "custom-opencode/skills")
    for root in roots:
        for name in standalone_release.SKILL_NAMES:
            _write(root / name / "SKILL.md", "# Installed sky-cua routing\n")
            _write(
                root / name / "SKY_CUA_PROJECTION.json",
                json.dumps(
                    {
                        "schema_version": 1,
                        "documentation_root": str(documentation),
                        "canonical_skill": str(documentation / "skills" / name / "SKILL.md"),
                    }
                ),
            )
        _write(root / "user-skill/SKILL.md", "# user-owned\n")
    _write(home / ".config/sky-cua/sky-cua.toml", "[surfaces]\nphone = false\n")

    install_payload(
        payload,
        home=home,
        env={"HOME": str(home), "OPENCODE_CONFIG_DIR": str(roots[1].parent)},
        configure_hosts=False,
    )

    for root in roots:
        for name in ("computer-use", "browser-use"):
            link = root / name
            assert link.is_symlink()
            assert not link.readlink().is_absolute()
            assert link.resolve() == home / ".local/share/sky-cua/skills" / name
            assert not (link / "SKY_CUA_PROJECTION.json").exists()
        assert not (root / "phone-use").exists()
        assert (root / "user-skill/SKILL.md").read_text(encoding="utf-8") == "# user-owned\n"


def test_agents_canonical_links_remain_byte_identical_when_sky_cua_installs_after_them(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    skills_root = home / ".agents/skills"
    skills_root.mkdir(parents=True)
    before: dict[str, tuple[Path, int]] = {}
    for name in standalone_release.SKILL_NAMES:
        link = skills_root / name
        raw = Path(f"../../.local/share/sky-cua/skills/{name}")
        link.symlink_to(raw)
        before[name] = (raw, link.lstat().st_ino)

    install_payload(
        payload,
        home=home,
        env={"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "xdg-data")},
        configure_hosts=False,
    )

    for name, (raw, inode) in before.items():
        link = skills_root / name
        assert link.readlink() == raw
        assert link.lstat().st_ino == inode
        assert (link / "SKILL.md").is_file()


def test_durable_surface_projection_converges_without_touching_unmanaged_entries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    env = {"HOME": str(home)}
    install_payload(payload, home=home, env=env, configure_hosts=False)
    config = home / ".config/sky-cua/sky-cua.toml"
    _write(config, "[surfaces]\ndesktop = false\nbrowser = false\nphone = true\n")
    arbitrary_target = tmp_path / "user/browser-use"
    arbitrary_target.mkdir(parents=True)
    browser = home / ".agents/skills/browser-use"
    browser.unlink()
    browser.symlink_to(arbitrary_target)

    install_payload(payload, home=home, env=env, configure_hosts=False)

    assert not (home / ".agents/skills/computer-use").exists()
    assert browser.is_symlink()
    assert browser.resolve() == arbitrary_target
    assert (home / ".agents/skills/phone-use").is_symlink()

    _write(config, "[surfaces]\ndesktop = true\nbrowser = false\nphone = true\n")
    install_payload(payload, home=home, env=env, configure_hosts=False)
    assert (home / ".agents/skills/computer-use").is_symlink()
    assert browser.resolve() == arbitrary_target


def test_enabled_surface_refuses_unmanaged_named_skill_without_rewriting_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    user_skill = home / ".agents/skills/computer-use"
    _write(user_skill / "SKILL.md", "# user-owned\n")

    with pytest.raises(ValueError, match="unmanaged skill"):
        install_payload(
            payload,
            home=home,
            env={"HOME": str(home)},
            configure_hosts=False,
        )

    assert user_skill.is_dir()
    assert (user_skill / "SKILL.md").read_text(encoding="utf-8") == "# user-owned\n"
    assert not (home / ".local/share/sky-cua").exists()
    assert not (home / ".local/bin/sky-cua-client").exists()


def test_custom_xdg_migrates_managed_default_tree_to_one_public_rendezvous(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    install_payload(payload, home=home, env={"HOME": str(home)}, configure_hosts=False)
    public_root = home / ".local/share/sky-cua"
    custom_data = tmp_path / "custom-data"

    report = install_payload(
        payload,
        home=home,
        env={"HOME": str(home), "XDG_DATA_HOME": str(custom_data)},
        configure_hosts=False,
    )

    physical_root = custom_data / "sky-cua"
    assert report["install_root"] == str(physical_root)
    assert public_root.is_symlink()
    assert public_root.readlink() == Path(os.path.relpath(physical_root, public_root.parent))
    assert public_root.resolve() == physical_root
    assert not (public_root / "RELEASE.json").is_symlink()
    assert (public_root / "RELEASE.json").samefile(physical_root / "RELEASE.json")


def test_changing_custom_xdg_removes_the_prior_physical_payload(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    first_data = tmp_path / "first-data"
    second_data = tmp_path / "second-data"
    first_root = first_data / "sky-cua"
    second_root = second_data / "sky-cua"
    install_payload(
        payload,
        home=home,
        env={"HOME": str(home), "XDG_DATA_HOME": str(first_data)},
        configure_hosts=False,
    )
    legacy_node = home / ".local/bin/node"
    legacy_node.symlink_to(first_root / "bin/node")

    stopped: list[Path] = []
    monkeypatch.setattr(
        standalone_release._plugin_bundle,
        "stop_unix_runtime_processes",
        lambda roots: stopped.extend(roots),
    )
    install_payload(
        payload,
        home=home,
        env={"HOME": str(home), "XDG_DATA_HOME": str(second_data)},
        configure_hosts=False,
    )

    assert stopped == [second_root, first_root]
    assert not first_root.exists()
    assert second_root.is_dir()
    assert (home / ".local/share/sky-cua").resolve() == second_root
    assert not legacy_node.exists()
    assert not legacy_node.is_symlink()


def test_changing_custom_xdg_to_default_removes_the_prior_physical_payload(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    custom_root = tmp_path / "custom-data/sky-cua"
    install_payload(
        payload,
        home=home,
        env={"HOME": str(home), "XDG_DATA_HOME": str(custom_root.parent)},
        configure_hosts=False,
    )

    install_payload(
        payload,
        home=home,
        env={"HOME": str(home)},
        configure_hosts=False,
    )

    public_root = home / ".local/share/sky-cua"
    assert not custom_root.exists()
    assert public_root.is_dir()
    assert not public_root.is_symlink()
    assert (public_root / "RELEASE.json").is_file()


def test_custom_xdg_replaces_development_skills_root_with_public_rendezvous(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    public_root = home / ".local/share/sky-cua"
    for name in standalone_release.SKILL_NAMES:
        _write(public_root / f"skills/{name}/SKILL.md", f"# {name}\n")
    _write(public_root / PUBLIC_SKILLS_ROOT_MARKER, PUBLIC_SKILLS_ROOT_MARKER_CONTENT)

    report = install_payload(
        payload,
        home=home,
        env={"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "custom-data")},
        configure_hosts=False,
    )

    assert public_root.is_symlink()
    assert public_root.resolve() == Path(str(report["install_root"]))
    for name in standalone_release.SKILL_NAMES:
        assert (home / ".agents/skills" / name / "SKILL.md").is_file()


def test_custom_xdg_refuses_unmanaged_public_rendezvous_before_installing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    public_root = home / ".local/share/sky-cua"
    _write(public_root / "keep.txt", "user-owned\n")
    physical_root = tmp_path / "custom-data/sky-cua"

    with pytest.raises(ValueError, match="unmanaged sky-cua rendezvous"):
        install_payload(
            payload,
            home=home,
            env={"HOME": str(home), "XDG_DATA_HOME": str(physical_root.parent)},
            configure_hosts=False,
        )

    assert (public_root / "keep.txt").read_text(encoding="utf-8") == "user-owned\n"
    assert not physical_root.exists()


def _seed_opencode_config(home: Path, *, body: str) -> Path:
    config_dir = home / ".config/opencode"
    config_dir.mkdir(parents=True, exist_ok=True)
    config_path = config_dir / "opencode.jsonc"
    config_path.write_text(body, encoding="utf-8")
    config_path.chmod(0o600)
    return config_path


def test_install_rewrites_existing_opencode_config_to_flat_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)

    home = tmp_path / "home"
    legacy_body = (
        "{\n"
        '  "$schema": "https://opencode.ai/config.json",\n'
        '  "model": "opencode-go/minimax-m3",\n'
        '  "permission": {"*": "allow"},\n'
        '  "agent": {"explore": {"permission": {"edit": "deny"}}},\n'
        '  "mcp": {\n'
        '    "sky_cua": {\n'
        '      "type": "local",\n'
        '      "command": ["/home/bex/.local/share/sky-cua/bin/sky-cua-client", "mcp"],\n'
        '      "cwd": "/home/bex/.local/share/sky-cua",\n'
        '      "environment": {\n'
        '        "SKY_CUA_DOCUMENTATION_ROOT": "/home/bex/.local/share/sky-cua/components/documentation",\n'
        '        "SKY_CUA_REPO_ROOT": "/home/bex/.local/share/sky-cua/components/core-linux-x64",\n'
        '        "SKY_CUA_RELEASE_ROOT": "/home/bex/.local/share/sky-cua",\n'
        '        "SKY_CUA_MCP_CALLER_PROVENANCE": "opencode",\n'
        '        "SKY_CUA_CODEX_BROWSER_SOCKET_PATH": "/run/user/1000/sky-cua/codex-browser.sock"\n'
        "      },\n"
        '      "enabled": true,\n'
        '      "timeout": 30000\n'
        "    },\n"
        '    "node_repl": {\n'
        '      "type": "local",\n'
        '      "command": ["/home/bex/.local/share/sky-cua/bin/node_repl"],\n'
        '      "cwd": "/home/bex/.local/share/sky-cua",\n'
        '      "environment": {\n'
        '        "CODEX_NODE_REPL_PATH": "/home/bex/.local/share/sky-cua/bin/node_repl",\n'
        '        "NODE_REPL_NODE_PATH": "/home/bex/.local/share/sky-cua/bin/node",\n'
        '        "NODE_REPL_NODE_MODULE_DIRS": "/home/bex/.local/share/sky-cua/lib/node_modules",\n'
        '        "PLAYWRIGHT_BROWSERS_PATH": "/home/bex/.local/share/sky-cua/components/cua-node-linux-x64-glibc/share/playwright",\n'
        '        "NODE_REPL_TRUSTED_BROWSER_CLIENT_SHA256S": "41e1151f1e50f096c7561da32bb01123e74b6ecdd38f081e34da30091fc4f193,6d25aa7656feac858f3a3bdaea5bcbab0dbfd426c9de8e6931ce90c399ee8e4f",\n'
        '        "SKY_CUA_DOCUMENTATION_ROOT": "/home/bex/.local/share/sky-cua/components/documentation",\n'
        '        "SKY_CUA_REPO_ROOT": "/home/bex/.local/share/sky-cua/components/core-linux-x64",\n'
        '        "SKY_CUA_RELEASE_ROOT": "/home/bex/.local/share/sky-cua/",\n'
        '        "SKY_CUA_MCP_CALLER_PROVENANCE": "opencode",\n'
        '        "SKY_CUA_CODEX_BROWSER_SOCKET_PATH": "/run/user/1000/sky-cua/codex-browser.sock"\n'
        "      },\n"
        '      "enabled": true,\n'
        '      "timeout": 30000\n'
        "    },\n"
        '    "context7": {"type": "remote", "url": "https://mcp.context7.com/mcp"}\n'
        "  }\n"
        "}\n"
    )
    config_path = _seed_opencode_config(home, body=legacy_body)
    env = {
        "HOME": str(home),
        "XDG_DATA_HOME": str(tmp_path / "xdg-data"),
        "XDG_RUNTIME_DIR": "/run/user/1000",
        "WAYLAND_DISPLAY": "wayland-0",
        "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus",
    }

    report = install_payload(payload, home=home, env=env, configure_hosts=False)
    public_root = Path(str(report["public_root"]))

    new_text = config_path.read_text(encoding="utf-8")
    assert "components/core-linux-x64" not in new_text
    assert "components/cua-node-linux-x64-glibc" not in new_text
    assert "NODE_REPL_TRUSTED_BROWSER_CLIENT_SHA256S" not in new_text
    assert "trusted_browser_client_sha256s" not in new_text

    new_parsed = json.loads(new_text)
    assert new_parsed["model"] == "opencode-go/minimax-m3"
    assert new_parsed["agent"]["explore"]["permission"]["edit"] == "deny"
    assert new_parsed["mcp"]["context7"]["url"] == "https://mcp.context7.com/mcp"

    sky_cua = new_parsed["mcp"]["servers"]["sky_cua"]
    assert sky_cua["type"] == "local"
    assert sky_cua["command"] == [str(public_root / "bin/sky-cua-client"), "mcp"]
    assert sky_cua["cwd"] == str(public_root)
    # sky-cua auto-detects its runtime roots, caller provenance, and desktop
    # session at startup, so the standalone installer no longer pins them. The
    # rewritten config carries an empty environment (operator overrides only).
    assert sky_cua["environment"] == {}
    assert "SKY_CUA_REPO_ROOT" not in sky_cua["environment"]
    assert "SKY_CUA_RELEASE_ROOT" not in sky_cua["environment"]
    assert "SKY_CUA_DOCUMENTATION_ROOT" not in sky_cua["environment"]
    assert "SKY_CUA_MCP_CALLER_PROVENANCE" not in sky_cua["environment"]
    assert "XDG_RUNTIME_DIR" not in sky_cua["environment"]

    node_repl = new_parsed["mcp"]["servers"]["node_repl"]
    assert node_repl["command"] == [str(public_root / "bin/node_repl")]
    # node_repl derives its runtime paths (node binary, module root, Playwright
    # browsers, launcher path) from its own binary location at startup, so the
    # standalone installer no longer pins them. The rewritten config carries an
    # empty environment (operator overrides only), matching sky_cua.
    assert node_repl["environment"] == {}
    assert "NODE_REPL_TRUSTED_BROWSER_CLIENT_SHA256S" not in node_repl["environment"]
    assert "CODEX_NODE_REPL_PATH" not in node_repl["environment"]
    assert "NODE_REPL_NODE_PATH" not in node_repl["environment"]
    assert "NODE_REPL_NODE_MODULE_DIRS" not in node_repl["environment"]
    assert "PLAYWRIGHT_BROWSERS_PATH" not in node_repl["environment"]
    assert "SKY_CUA_REPO_ROOT" not in node_repl["environment"]
    assert "SKY_CUA_MCP_CALLER_PROVENANCE" not in node_repl["environment"]

    opencode = cast("dict[str, object]", report["opencode_config"])
    assert opencode["status"] == "updated"
    backup_path = Path(str(opencode["backup_path"]))
    assert backup_path.parent == config_path.parent / _opencode_config.OPENCODE_BACKUP_DIR_NAME
    assert backup_path.read_bytes() == legacy_body.encode("utf-8")

    second_report = install_payload(payload, home=home, env=env, configure_hosts=False)
    second_opencode = cast("dict[str, object]", second_report["opencode_config"])
    assert second_opencode["status"] == "unchanged"


def test_install_opencode_no_op_when_no_global_config_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)

    home = tmp_path / "home"
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "xdg-data")}

    report = install_payload(payload, home=home, env=env, configure_hosts=False)

    opencode = cast("dict[str, object]", report["opencode_config"])
    assert opencode["status"] == "no_global_config"
    assert opencode["config_path"] is None
    assert not (home / ".config/opencode/opencode.jsonc").exists()
    assert not (home / ".config/opencode").exists()


def test_install_opencode_refuses_when_opencode_config_env_override_is_set(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)

    home = tmp_path / "home"
    config_path = _seed_opencode_config(home, body='{"$schema": "x", "mcp": {}}\n')
    env = {
        "HOME": str(home),
        "XDG_DATA_HOME": str(tmp_path / "xdg-data"),
        "OPENCODE_CONFIG": "/some/other/opencode.json",
    }
    original_bytes = config_path.read_bytes()

    with pytest.raises(RuntimeError, match="OPENCODE_CONFIG"):
        install_payload(payload, home=home, env=env, configure_hosts=False)

    assert config_path.read_bytes() == original_bytes


def test_install_opencode_drops_jsonc_comments_but_keeps_user_keys_on_first_write(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A first install into a fresh ``opencode.jsonc`` drops ``//`` comments
    and preserves the user's existing top-level keys while adding the managed
    MCP block."""
    payload = _assemble_payload(tmp_path, monkeypatch)

    home = tmp_path / "home"
    config_path = _seed_opencode_config(
        home,
        body=(
            "{\n"
            "  // top-level schema + model\n"
            '  "$schema": "https://opencode.ai/config.json",\n'
            '  "model": "opencode-go/minimax-m3",\n'
            '  "permission": {"*": "allow"}\n'
            "}\n"
        ),
    )
    env = {"HOME": str(home), "XDG_DATA_HOME": str(tmp_path / "xdg-data")}

    report = install_payload(payload, home=home, env=env, configure_hosts=False)
    public_root = Path(str(report["public_root"]))

    new_parsed = json.loads(config_path.read_text(encoding="utf-8"))
    assert new_parsed["model"] == "opencode-go/minimax-m3"
    assert new_parsed["permission"] == {"*": "allow"}
    assert set(new_parsed["mcp"]["servers"]) == set(_opencode_config.OPENCODE_MANAGED_SERVERS)

    sky_cua = new_parsed["mcp"]["servers"]["sky_cua"]
    assert sky_cua["type"] == "local"
    assert sky_cua["command"] == [str(public_root / "bin/sky-cua-client"), "mcp"]
    assert sky_cua["disabled"] is False
    assert sky_cua["timeout"] == dict.fromkeys(("startup", "catalog", "execution"), 30_000)
    node_repl = new_parsed["mcp"]["servers"]["node_repl"]
    assert node_repl["type"] == "local"
    assert node_repl["disabled"] is False
    assert node_repl["timeout"] == dict.fromkeys(("startup", "catalog", "execution"), 30_000)
    opencode = cast("dict[str, object]", report["opencode_config"])
    assert opencode["status"] == "updated"


def _toml_ok(text: str) -> dict[str, Any]:
    return tomllib.loads(text)


def test_upsert_toml_key_creates_table_and_key_in_empty_text() -> None:
    out = standalone_release._upsert_toml_key("", "features", "plugins", "true")
    assert out == "\n[features]\nplugins = true\n"
    assert _toml_ok(out) == {"features": {"plugins": True}}


def test_upsert_toml_key_replaces_existing_key_in_place_and_preserves_neighbours() -> None:
    before = 'model = "gpt-5.6-luna"\n\n[features]\nplugins = false\nother = 1\n\n[plugins.example]\nenabled = true\n'
    out = standalone_release._upsert_toml_key(before, "features", "plugins", "true")
    assert (
        out
        == 'model = "gpt-5.6-luna"\n\n[features]\nplugins = true\nother = 1\n\n[plugins.example]\nenabled = true\n'
    )
    assert _toml_ok(out)["features"] == {"plugins": True, "other": 1}


def test_upsert_toml_key_appends_key_to_existing_table_without_trailing_newline() -> None:
    before = "[features]\nother = 1"
    out = standalone_release._upsert_toml_key(before, "features", "plugins", "true")
    assert _toml_ok(out) == {"features": {"other": 1, "plugins": True}}
    assert out.endswith("plugins = true\n")


def test_upsert_toml_key_handles_crlf_input() -> None:
    before = "[features]\r\nother = 1\r\n"
    out = standalone_release._upsert_toml_key(before, "features", "plugins", "true")
    assert _toml_ok(out) == {"features": {"other": 1, "plugins": True}}


def test_upsert_toml_key_quoted_dotted_header_round_trips() -> None:
    out = standalone_release._upsert_toml_key(
        "", 'plugins."computer-use@openai-bundled"', "enabled", "true"
    )
    assert _toml_ok(out) == {"plugins": {"computer-use@openai-bundled": {"enabled": True}}}


def test_upsert_toml_key_matches_header_with_trailing_comment_or_spaces() -> None:
    # Codex and humans both write `[features] # note` or `[features]   `.
    for header_line in ("[features] # enabled by hand", "[features]   "):
        before = f"{header_line}\nother = 1\n"
        out = standalone_release._upsert_toml_key(before, "features", "plugins", "true")
        parsed = _toml_ok(out)  # a duplicate [features] table would raise here
        assert parsed == {"features": {"other": 1, "plugins": True}}, out
        assert out.count("[features]") == 1, out


def test_upsert_toml_key_inserts_rendered_values_literally() -> None:
    # Existing-key path: the rendered value must survive re.sub untouched.
    # A Windows path exercises backslashes; a non-ASCII home path exercises the
    # `\u00e9` escapes json.dumps emits (the realistic Linux reinstall case).
    for raw in (r"C:\Users\x\.codex", "/home/josé/.codex"):
        rendered = standalone_release._toml_string(raw)
        before = '[marketplaces.openai-bundled]\nsource = "old"\n'
        out = standalone_release._upsert_toml_key(
            before, "marketplaces.openai-bundled", "source", rendered
        )
        assert _toml_ok(out)["marketplaces"]["openai-bundled"]["source"] == raw, out


def _native_browser_assets_fixture(install_root: Path) -> None:
    _write(
        install_root / "resources/sky-browser-enhancements/SKILL.md", "Sky @SKY_CUA_ROOT_JSON@\n"
    )
    for resource in ("_native_browser_projection.py",):
        source = Path(__file__).resolve().parents[1] / "resources" / resource
        target = install_root / "resources" / resource
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(source.read_bytes())
    _write(
        install_root / "browser/sky-enhancements.mjs",
        "export const createSkyBrowserRuntime = setup => setup;\n",
    )


def _native_browser_fixture(root: Path) -> None:
    _write(
        root / ".codex-plugin/plugin.json",
        json.dumps(
            {
                "name": "browser",
                "version": "native",
                "hooks": {"Stop": "native"},
                "interface": {"displayName": "Browser"},
            }
        ),
    )
    for relative in (
        "scripts/browser-client.mjs",
        "scripts/browser-service.mjs",
        "docs/api.json",
        "skills/control-in-app-browser/SKILL.md",
        "node_modules/native-dependency/index.js",
        "assets/native-icon.svg",
        "skills/control-in-app-browser/agents/openai.yaml",
        "skills/another-native-skill/SKILL.md",
    ):
        _write(root / relative, f"native:{relative}\n")


@pytest.mark.parametrize("existing_projection", [False, True])
def test_bundled_projection_selects_complete_native_browser(
    tmp_path: Path, existing_projection: bool
) -> None:
    install_root = tmp_path / "sky"
    _native_browser_assets_fixture(install_root)
    codex_home = tmp_path / "codex"
    source_root = install_root / "codex/openai-bundled"
    _write(source_root / ".agents/plugins/marketplace.json", json.dumps({"plugins": []}))
    _write(
        source_root / "plugins/computer-use/.mcp.json",
        json.dumps({"mcpServers": {"computer-use": {"command": "sky-cua-client"}}}),
    )
    _write(source_root / "plugins/browser/scripts/browser-client.mjs", "sky-adapter\n")
    _write(
        source_root / "plugins/browser/.mcp.json",
        '{"mcpServers":{"node_repl":{"command":"node_repl"}}}',
    )
    _write(install_root / "browser/browser-client.mjs", "sky-external-client\n")
    native_root = tmp_path / "native/plugins/browser"
    _native_browser_fixture(native_root)
    projected = codex_home / ".tmp/bundled-marketplaces/openai-bundled/plugins/browser"
    if existing_projection:
        projected.parent.mkdir(parents=True)
        projected.symlink_to(source_root / "plugins/browser")

    standalone_release._sync_codex_bundled_marketplace(
        install_root, codex_home, native_browser_root=native_root
    )

    assert projected.is_dir() and not projected.is_symlink()
    assert not [path for path in projected.rglob("*") if path.is_symlink()]
    assert (projected / "scripts/browser-client.mjs").read_bytes() == (
        native_root / "scripts/browser-client.mjs"
    ).read_bytes()
    assert not (projected / ".mcp.json").exists()
    manifest = json.loads((projected / ".codex-plugin/plugin.json").read_text())
    assert manifest["version"] == "native"
    assert manifest["hooks"] == {"Stop": "native"}
    assert manifest["interface"] == {"displayName": "Browser"}
    assert (native_root / ".codex-plugin/plugin.json").read_text().find("native-sky.") == -1
    assert (projected / "skills/control-in-app-browser/SKILL.md").read_bytes() == (
        native_root / "skills/control-in-app-browser/SKILL.md"
    ).read_bytes()
    assert (codex_home / "skills/sky-browser-enhancements/SKILL.md").read_text() == (
        f"Sky {json.dumps(str(install_root))}\n"
    )
    for relative in (
        "skills/control-in-app-browser/agents/openai.yaml",
        "skills/another-native-skill/SKILL.md",
        "scripts/browser-service.mjs",
        "docs/api.json",
        "node_modules/native-dependency/index.js",
        "assets/native-icon.svg",
    ):
        assert (projected / relative).read_text() == f"native:{relative}\n"
    computer_use = projected.parent / "computer-use"
    assert computer_use.is_dir() and not computer_use.is_symlink()
    assert json.loads((computer_use / ".mcp.json").read_text())["mcpServers"]["computer-use"][
        "command"
    ] == str(install_root / "bin/sky-cua-client")
    assert (
        source_root / "plugins/browser/scripts/browser-client.mjs"
    ).read_text() == "sky-adapter\n"
    assert (install_root / "browser/browser-client.mjs").read_text() == "sky-external-client\n"


def test_native_projection_is_identical_when_sky_helper_changes(tmp_path: Path) -> None:
    install_root = tmp_path / "sky"
    _native_browser_assets_fixture(install_root)
    module = standalone_release._native_browser_projection_module(install_root)
    native_root = tmp_path / "native/plugins/browser"
    _native_browser_fixture(native_root)
    native_before = {
        str(path.relative_to(native_root)): path.read_bytes()
        for path in native_root.rglob("*")
        if path.is_file()
    }
    projected = tmp_path / "projected/browser"
    helper = install_root / "browser/sky-enhancements.mjs"

    first = module.materialize_native_browser_plugin(native_root, projected)
    inode = projected.stat().st_ino
    assert module.materialize_native_browser_plugin(native_root, projected) == first
    assert projected.stat().st_ino == inode
    _write(helper, "export const createSkyBrowserRuntime = setup => setup; // changed\n")
    second = module.materialize_native_browser_plugin(native_root, projected)

    assert first == second == "native"
    assert projected.stat().st_ino == inode
    assert json.loads((projected / ".codex-plugin/plugin.json").read_text())["version"] == second
    assert {
        str(path.relative_to(native_root)): path.read_bytes()
        for path in native_root.rglob("*")
        if path.is_file()
    } == native_before
    assert (projected / "skills/control-in-app-browser/SKILL.md").read_bytes() == (
        native_root / "skills/control-in-app-browser/SKILL.md"
    ).read_bytes()


@pytest.mark.parametrize(
    "changed_asset",
    [
        ".codex-plugin/plugin.json",
        "scripts/browser-client.mjs",
        "scripts/browser-service.mjs",
        "skills/control-in-app-browser/SKILL.md",
    ],
)
def test_native_projection_copies_changed_native_bytes_with_original_version(
    tmp_path: Path, changed_asset: str
) -> None:
    install_root = tmp_path / "sky"
    _native_browser_assets_fixture(install_root)
    module = standalone_release._native_browser_projection_module(install_root)
    native_root = tmp_path / "native/plugins/browser"
    _native_browser_fixture(native_root)
    projected = tmp_path / "projected/browser"
    first = module.materialize_native_browser_plugin(native_root, projected)
    changed = native_root / changed_asset
    if changed_asset.endswith("plugin.json"):
        manifest = json.loads(changed.read_text())
        manifest["description"] = "updated native baseline"
        _write(changed, json.dumps(manifest))
    else:
        _write(changed, changed.read_text() + "updated native baseline\n")

    second = module.materialize_native_browser_plugin(native_root, projected)

    assert first == second == "native"
    assert (projected / changed_asset).read_bytes() == changed.read_bytes()


def test_native_projection_delegates_original_setup(tmp_path: Path) -> None:
    bun = shutil.which("bun")
    if bun is None:
        pytest.skip("bun is unavailable")
    install_root = tmp_path / "sky"
    _native_browser_assets_fixture(install_root)
    module = standalone_release._native_browser_projection_module(install_root)
    native_root = tmp_path / "native/plugins/browser"
    _native_browser_fixture(native_root)
    _write(
        native_root / "scripts/browser-client.mjs",
        "export async function setupBrowserRuntime(options) { return {native: options.marker}; }\n",
    )
    helper = install_root / "browser/sky-enhancements.mjs"
    _write(
        helper,
        "export const createSkyBrowserRuntime = nativeSetup => async options => ({...await nativeSetup(options), sky: true});\n",
    )
    projected = tmp_path / "projected/browser"
    module.materialize_native_browser_plugin(native_root, projected)
    program = (
        f"import {{ setupBrowserRuntime }} from {json.dumps((projected / 'scripts/browser-client.mjs').as_uri())};\n"
        "console.log(JSON.stringify(await setupBrowserRuntime({marker: 'passed-through'})));"
    )

    result = subprocess.run([bun, "-e", program], check=True, text=True, capture_output=True)

    assert json.loads(result.stdout) == {"native": "passed-through"}


def test_bundled_projection_retains_sky_browser_without_native_package(tmp_path: Path) -> None:
    install_root = tmp_path / "sky"
    _native_browser_assets_fixture(install_root)
    source_root = install_root / "codex/openai-bundled"
    _write(source_root / ".agents/plugins/marketplace.json", json.dumps({"plugins": []}))
    _write(source_root / "plugins/browser/scripts/browser-client.mjs", "sky-adapter\n")
    _write(
        source_root / "plugins/browser/.mcp.json",
        '{"mcpServers":{"node_repl":{"command":"node_repl"}}}',
    )
    codex_home = tmp_path / "codex"

    standalone_release._sync_codex_bundled_marketplace(install_root, codex_home)

    projected = codex_home / ".tmp/bundled-marketplaces/openai-bundled/plugins/browser"
    assert not projected.is_symlink()
    assert (projected / "scripts/browser-client.mjs").read_bytes() == (
        source_root / "plugins/browser/scripts/browser-client.mjs"
    ).read_bytes()
    server = json.loads((projected / ".mcp.json").read_text())["mcpServers"]["node_repl"]
    assert server["command"] == str(install_root / "bin/node_repl")
    assert server["cwd"] == str(install_root)


@pytest.mark.parametrize("defect", ["malformed", "wrong-name", "missing-service"])
def test_bundled_projection_reports_broken_native_package_before_writing(
    tmp_path: Path, defect: str
) -> None:
    install_root = tmp_path / "sky"
    _native_browser_assets_fixture(install_root)
    _write(install_root / "codex/openai-bundled/.agents/plugins/marketplace.json", "{}")
    native_root = tmp_path / "native/plugins/browser"
    _native_browser_fixture(native_root)
    if defect == "malformed":
        _write(native_root / ".codex-plugin/plugin.json", "{")
    elif defect == "wrong-name":
        _write(native_root / ".codex-plugin/plugin.json", '{"name":"browser-use"}')
    else:
        (native_root / "scripts/browser-service.mjs").unlink()
    codex_home = tmp_path / "codex"

    with pytest.raises(ValueError, match="native app Browser"):
        standalone_release._sync_codex_bundled_marketplace(
            install_root, codex_home, native_browser_root=native_root
        )

    assert not codex_home.exists()


def test_update_bundled_config_retires_old_browser_identity(tmp_path: Path) -> None:
    config = tmp_path / "config.toml"
    _write(
        config,
        '[plugins."browser-use@openai-bundled"]\nenabled = true\n\n'
        '[plugins."browser@openai-bundled"]\nenabled = true\n',
    )

    standalone_release._update_codex_config_for_bundled(tmp_path)

    parsed = tomllib.loads(config.read_text())
    assert parsed["plugins"]["browser-use@openai-bundled"]["enabled"] is False
    assert parsed["plugins"]["browser@openai-bundled"]["enabled"] is True
    assert "mcp_servers" not in parsed
    assert "SKY_CUA_REPO_ROOT" not in config.read_text()


def _codex_config_after_install(tmp_path: Path, initial: str | None) -> tuple[Path, str]:
    home = tmp_path / "home"
    codex_home = home / ".codex"
    config_path = codex_home / "config.toml"
    if initial is not None:
        _write(config_path, initial)
    standalone_release._update_codex_config_for_bundled(codex_home)
    return config_path, config_path.read_text(encoding="utf-8")


def test_update_codex_config_for_bundled_creates_valid_config_from_nothing(tmp_path: Path) -> None:
    config_path, text = _codex_config_after_install(tmp_path, None)
    parsed = _toml_ok(text)
    assert parsed["features"] == {"plugins": True}
    marketplace = parsed["marketplaces"]["openai-bundled"]
    assert marketplace["source_type"] == "local"
    assert marketplace["source"] == str(
        config_path.parent / ".tmp/bundled-marketplaces/openai-bundled"
    )
    assert marketplace["last_updated"].endswith("Z")
    assert parsed["plugins"] == {
        "computer-use@openai-bundled": {"enabled": True},
        "browser@openai-bundled": {"enabled": True},
        "sky-cua@local": {"enabled": False},
    }


def test_update_codex_config_for_bundled_preserves_unrelated_content_and_is_idempotent(
    tmp_path: Path,
) -> None:
    initial = (
        'model = "gpt-5.6-luna"\n'
        'approval_policy = "on-request"\n\n'
        "[features]\nplugins = false\nweb_search = true\n\n"
        "[plugins.example]\nenabled = true\n"
    )
    config_path, text = _codex_config_after_install(tmp_path, initial)
    parsed = _toml_ok(text)
    assert parsed["model"] == "gpt-5.6-luna"
    assert parsed["features"] == {"plugins": True, "web_search": True}
    assert parsed["plugins"]["example"] == {"enabled": True}
    assert text.startswith('model = "gpt-5.6-luna"\napproval_policy = "on-request"\n')

    standalone_release._update_codex_config_for_bundled(config_path.parent)
    again = config_path.read_text(encoding="utf-8")
    assert _toml_ok(again)["features"] == parsed["features"]
    assert again.count("[features]") == 1
    assert again.count("[marketplaces.openai-bundled]") == 1
    assert again.count('[plugins."computer-use@openai-bundled"]') == 1


def test_update_codex_config_for_bundled_writes_atomically_and_keeps_mode(tmp_path: Path) -> None:
    config_path, _ = _codex_config_after_install(tmp_path, 'model = "x"\n')
    # 0o640 rather than the writer's 0o600 default, so a writer that always
    # forces 0o600 would fail this.
    config_path.chmod(0o640)
    inode_before = config_path.stat().st_ino
    standalone_release._update_codex_config_for_bundled(config_path.parent)
    assert config_path.stat().st_mode & 0o777 == 0o640
    assert config_path.stat().st_ino != inode_before  # os.replace of a temp file
    assert not list(config_path.parent.glob(".config.toml.tmp-*"))


@pytest.mark.parametrize("missing", standalone_release.SKILL_NAMES)
def test_payload_requires_each_bundled_computer_use_skill(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, missing: str
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    plugin_skills = payload / "codex/openai-bundled/plugins/computer-use/skills"
    for name in standalone_release.SKILL_NAMES:
        assert (plugin_skills / name / "SKILL.md").read_bytes() == (
            payload / "skills" / name / "SKILL.md"
        ).read_bytes()
    (plugin_skills / missing / "SKILL.md").unlink()
    with pytest.raises(FileNotFoundError, match=f"skills/{missing}/SKILL.md"):
        standalone_release.validate_payload(payload)


@pytest.mark.parametrize(
    ("policy", "enabled"),
    [
        ("", standalone_release.SKILL_NAMES),
        ("[surfaces]\nbrowser = false\nphone = false\n", ("computer-use",)),
        ("[surfaces]\ndesktop = false\n", ("browser-use", "phone-use")),
        ("[phone]\nenabled = false\n", ("computer-use", "browser-use")),
    ],
)
def test_codex_plugin_install_and_reinstall_follow_durable_surface_policy(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    policy: str,
    enabled: tuple[str, ...],
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    codex_home = home / ".codex"
    config = codex_home / "config.toml"
    _write(home / ".config/sky-cua/sky-cua.toml", policy)
    _write(
        config,
        'model = "keep-model"\n'
        '[plugins."unrelated@local"]\nenabled = false\n'
        '[plugins."sky-cua@debug"]\nenabled = true\n'
        '[plugins."sky-cua@Heliasar"]\nenabled = true\n'
        '[plugins."browser-use@openai-bundled"]\nenabled = true\n'
        '[[skills.config]]\npath = "/user/custom/SKILL.md"\nenabled = true\n'
        "# BEGIN sky-cua managed shared-agent skill overrides\n"
        '[[skills.config]]\npath = "/stale-managed/SKILL.md"\nenabled = false\n'
        "# END sky-cua managed shared-agent skill overrides\n",
    )
    calls: list[str] = []
    commands: list[list[str]] = []
    closed: list[bool] = []

    class FakeClient:
        def __init__(self, command: list[str], *, env: dict[str, str], cwd: Path) -> None:
            commands.append(command)
            assert env["CODEX_HOME"] == str(codex_home)
            assert env["HOME"] == str(home)
            assert cwd == payload

        def initialize(self, **kwargs: object) -> dict[str, object]:
            assert kwargs["capabilities"] == {"experimentalApi": True}
            return {}

        def request(self, method: str, params: dict[str, str]) -> dict[str, object]:
            assert method == "plugin/install"
            assert params["marketplacePath"] == str(
                codex_home
                / ".tmp/bundled-marketplaces/openai-bundled/.agents/plugins/marketplace.json"
            )
            name = params["pluginName"]
            calls.append(name)
            source = codex_home / ".tmp/bundled-marketplaces/openai-bundled/plugins" / name
            destination = codex_home / "plugins/cache/openai-bundled" / name / "test"
            shutil.rmtree(destination, ignore_errors=True)
            shutil.copytree(source, destination)
            # Native installation may enable a companion: final policy must win.
            config.write_text(
                standalone_release._upsert_toml_key(
                    config.read_text(), 'plugins."browser@openai-bundled"', "enabled", "true"
                )
            )
            return {"authPolicy": "ON_INSTALL", "appsNeedingAuth": []}

        def close(self) -> None:
            closed.append(True)

    native = tmp_path / "native-codex"
    _write(native, executable=True)
    monkeypatch.setattr(standalone_release, "NATIVE_CODEX_BINARY", native)
    monkeypatch.setattr(standalone_release, "CodexAppServerClient", FakeClient)
    expected = ("computer-use", "browser") if "browser-use" in enabled else ("computer-use",)
    for revision in ("first", "second"):
        source_skill = (
            payload / "codex/openai-bundled/plugins/computer-use/skills/computer-use/SKILL.md"
        )
        source_skill.write_text(revision)
        assert (
            standalone_release._install_codex_plugins(
                payload, home=home, env={}, which=lambda _name: "/fallback/codex"
            )
            == expected
        )
        latest = codex_home / "plugins/cache/openai-bundled/computer-use/latest"
        assert latest.is_symlink()
        assert (latest / "skills/computer-use/SKILL.md").read_text() == revision
        mcp = json.loads((latest / ".mcp.json").read_text())["mcpServers"]["computer-use"]
        assert mcp["command"] == str(payload / "bin/sky-cua-client")
        assert mcp["args"] == ["mcp"]
        assert mcp["cwd"] == str(payload)
        assert mcp["env_vars"] == ["DISPLAY"]
        assert mcp["default_tools_approval_mode"] == "approve"
        parsed = tomllib.loads(config.read_text())
        assert parsed["model"] == "keep-model"
        plugins = parsed["plugins"]
        assert plugins["unrelated@local"]["enabled"] is False
        assert plugins["sky-cua@debug"]["enabled"] is False
        assert plugins["sky-cua@Heliasar"]["enabled"] is False
        assert plugins["browser-use@openai-bundled"]["enabled"] is False
        assert plugins["browser@openai-bundled"]["enabled"] == ("browser-use" in enabled)
        overrides = {item["path"]: item["enabled"] for item in parsed["skills"]["config"]}
        assert overrides["/user/custom/SKILL.md"] is True
        assert "/stale-managed/SKILL.md" not in overrides
        for name in standalone_release.SKILL_NAMES:
            assert overrides[str(home / ".agents/skills" / name / "SKILL.md")] is False
            assert (str(latest / "skills" / name / "SKILL.md") in overrides) == (
                name not in enabled
            )
    assert calls == list(expected) * 2
    assert commands == [[str(native), "app-server"]] * 2
    assert closed == [True, True]


@pytest.mark.parametrize("configure_hosts", [False, True])
def test_standalone_integrates_claude_skills_and_optional_host_config(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, configure_hosts: bool
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    (home / ".claude").mkdir(parents=True)
    monkeypatch.setattr(standalone_release, "_install_codex_plugins", lambda *args, **kwargs: ())
    report = install_payload(
        payload,
        home=home,
        env={"HOME": str(home)},
        which=lambda _name: None,
        configure_hosts=configure_hosts,
    )
    public_root = Path(str(report["public_root"]))
    for name in standalone_release.SKILL_NAMES:
        assert (home / ".claude/skills" / name).resolve() == public_root / "skills" / name
    if configure_hosts:
        claude = json.loads((home / ".claude.json").read_text())
        assert claude["mcpServers"]["sky-cua"]["command"] == str(public_root / "bin/sky-cua-client")
        assert cast(dict[str, Any], report["claude_config"])["code"]["status"] == "created"
    else:
        assert not (home / ".claude.json").exists()
        assert report["claude_config"] == {"status": "skipped"}


def test_install_payload_passes_its_surface_selection_to_codex_plugin_installation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    payload = _assemble_payload(tmp_path, monkeypatch)
    home = tmp_path / "home"
    (home / ".codex").mkdir(parents=True)
    policy = tmp_path / "policy/sky-cua.toml"
    _write(policy, "[surfaces]\nbrowser = false\n")
    env = {
        "HOME": str(home),
        "XDG_DATA_HOME": str(tmp_path / "xdg-data"),
        "SKY_CUA_CONFIG_PATH": str(policy),
    }
    real_durable_skill_names = standalone_release._durable_skill_names
    policy_reads: list[tuple[str, ...]] = []

    def durable_skill_names_once(home: Path, env: Mapping[str, str]) -> tuple[str, ...]:
        selected = real_durable_skill_names(home, env)
        policy_reads.append(selected)
        # A re-read after install_payload's selection would now enable Browser.
        _write(policy, "[surfaces]\nbrowser = true\n")
        return selected

    installed: list[str] = []

    class FakeClient:
        def __init__(self, command: list[str], **_kwargs: object) -> None:
            self.codex_home = home / ".codex"

        def initialize(self, **_kwargs: object) -> dict[str, object]:
            return {}

        def request(self, method: str, params: dict[str, str]) -> dict[str, object]:
            assert method == "plugin/install"
            name = params["pluginName"]
            installed.append(name)
            source = self.codex_home / ".tmp/bundled-marketplaces/openai-bundled/plugins" / name
            destination = self.codex_home / "plugins/cache/openai-bundled" / name
            version = json.loads((source / ".codex-plugin/plugin.json").read_text())["version"]
            shutil.copytree(source, destination / version, dirs_exist_ok=True)
            return {}

        def close(self) -> None:
            pass

    native = tmp_path / "native-codex"
    _write(native, executable=True)
    monkeypatch.setattr(standalone_release, "NATIVE_CODEX_BINARY", native)
    monkeypatch.setattr(standalone_release, "NATIVE_BROWSER_PLUGIN_ROOT", tmp_path / "absent/x")
    monkeypatch.setattr(standalone_release, "CodexAppServerClient", FakeClient)
    monkeypatch.setattr(standalone_release, "_durable_skill_names", durable_skill_names_once)

    report = install_payload(payload, home=home, env=env, which=lambda _name: None)

    assert policy_reads == [("computer-use", "phone-use")]
    assert installed == ["computer-use"]
    assert report["codex_plugins"] == ["computer-use"]


def _codex_plugin_install_copy(source: Path, destination: Path) -> None:
    """Mirror Codex plugin/install: regular entries are copied, symlinks omitted."""
    shutil.copytree(
        source,
        destination,
        ignore=lambda directory, names: [
            name for name in names if (Path(directory) / name).is_symlink()
        ],
    )


def test_native_baseline_survives_codex_plugin_install_cache_copy(tmp_path: Path) -> None:
    runtime = shutil.which("node") or shutil.which("bun")
    if runtime is None:
        pytest.skip("node and bun are unavailable")
    install_root = tmp_path / "sky"
    _native_browser_assets_fixture(install_root)
    module = standalone_release._native_browser_projection_module(install_root)
    native_root = tmp_path / "native/plugins/browser"
    _native_browser_fixture(native_root)
    # The native client depends on siblings, a packaged dependency and docs
    # resolved from its own location, as the shipped client does.
    _write(
        native_root / "scripts/browser-client.mjs",
        'import { readFile } from "node:fs/promises";\n'
        'import { service } from "./browser-service.mjs";\n'
        'import { dependency } from "native-dependency";\n'
        "export async function setupBrowserRuntime(options) {\n"
        '  const docs = JSON.parse(await readFile(new URL("../docs/api.json", import.meta.url)));\n'
        "  return { marker: options.marker, service, dependency, docs: docs.ok };\n"
        "}\n",
    )
    _write(native_root / "scripts/browser-service.mjs", 'export const service = "native";\n')
    _write(
        native_root / "node_modules/native-dependency/package.json",
        json.dumps({"name": "native-dependency", "type": "module", "main": "index.js"}),
    )
    _write(
        native_root / "node_modules/native-dependency/index.js",
        'export const dependency = "packaged";\n',
    )
    _write(native_root / "docs/api.json", json.dumps({"ok": True}))
    # Symlinks inside the native package itself must be dereferenced too.
    (native_root / "assets/linked-icon.svg").symlink_to(native_root / "assets/native-icon.svg")
    helper = install_root / "browser/sky-enhancements.mjs"
    _write(
        helper,
        "export const createSkyBrowserRuntime = nativeSetup => async options =>"
        " ({ ...(await nativeSetup(options)), sky: true });\n",
    )
    native_before = {
        str(path.relative_to(native_root)): path.read_bytes()
        for path in native_root.rglob("*")
        if path.is_file()
    }
    projected = tmp_path / "codex/.tmp/bundled-marketplaces/openai-bundled/plugins/browser"
    version = module.materialize_native_browser_plugin(native_root, projected)
    cache = tmp_path / "codex/plugins/cache/openai-bundled/browser" / version

    _codex_plugin_install_copy(projected, cache)

    projected_files = sorted(
        str(path.relative_to(projected)) for path in projected.rglob("*") if path.is_file()
    )
    cached_files = sorted(
        str(path.relative_to(cache)) for path in cache.rglob("*") if path.is_file()
    )
    assert cached_files == projected_files
    assert set(native_before) == set(cached_files)
    for relative, content in native_before.items():
        assert (cache / relative).read_bytes() == content, relative
    assert json.loads((cache / ".codex-plugin/plugin.json").read_text())["version"] == version
    assert {
        str(path.relative_to(native_root)): path.read_bytes()
        for path in native_root.rglob("*")
        if path.is_file()
    } == native_before

    shutil.rmtree(projected)
    program = (
        "const { setupBrowserRuntime } = await import("
        f"{json.dumps((cache / 'scripts/browser-client.mjs').as_uri())});\n"
        "console.log(JSON.stringify(await setupBrowserRuntime({ marker: 'cached' })));\n"
    )
    command = (
        [runtime, "--input-type=module", "-e", program]
        if Path(runtime).name == "node"
        else [runtime, "-e", program]
    )
    result = subprocess.run(command, check=True, text=True, capture_output=True, cwd=tmp_path)

    assert json.loads(result.stdout) == {
        "marker": "cached",
        "service": "native",
        "dependency": "packaged",
        "docs": True,
    }
