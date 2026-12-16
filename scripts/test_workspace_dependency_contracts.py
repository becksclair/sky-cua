"""Regression contracts for workspace dependencies with runtime-sensitive features."""

from __future__ import annotations

import re
import tomllib
from collections.abc import Iterator
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]


def _iter_manifest_dependency_tables(
    manifest: dict[str, Any],
) -> Iterator[tuple[str, dict[str, Any]]]:
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        table = manifest.get(section)
        if isinstance(table, dict):
            yield section, table
    targets = manifest.get("target")
    if isinstance(targets, dict):
        for target_cfg, target_table in targets.items():
            if not isinstance(target_table, dict):
                continue
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                table = target_table.get(section)
                if isinstance(table, dict):
                    yield f"target.{target_cfg}.{section}", table


def test_atspi_excludes_unused_unbounded_p2p_initialization() -> None:
    workspace = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    atspi = workspace["workspace"]["dependencies"]["atspi"]
    atspi_connection = workspace["workspace"]["dependencies"]["atspi-connection"]

    assert atspi["default-features"] is False
    assert set(atspi["features"]) == {"tokio", "proxies", "wrappers"}
    assert atspi_connection["default-features"] is False
    assert set(atspi_connection["features"]) == {"wrappers"}


def test_resolved_atspi_connection_graph_excludes_p2p() -> None:
    root = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text())
    workspace = root["workspace"]["dependencies"]
    guarded = {"atspi", "atspi-connection"}
    forbidden = {"default", "p2p"}
    for path in (REPO_ROOT / "crates").glob("*/Cargo.toml"):
        manifest = tomllib.loads(path.read_text())
        for section, table in _iter_manifest_dependency_tables(manifest):
            for name, spec in table.items():
                inherited = (
                    workspace.get(name, {})
                    if isinstance(spec, dict) and spec.get("workspace")
                    else spec
                )
                package = inherited.get("package", name) if isinstance(inherited, dict) else name
                if package not in guarded:
                    continue
                assert isinstance(spec, dict) and spec.get("workspace"), (path, section, name)
                assert inherited["default-features"] is False
                assert not spec.get("default-features", False)
                assert forbidden.isdisjoint(inherited.get("features", []))
                assert forbidden.isdisjoint(spec.get("features", [])), (path, section, name)
                blocked = {f"{name}{suffix}/{flag}" for suffix in ("", "?") for flag in forbidden}
                for features in manifest.get("features", {}).values():
                    assert blocked.isdisjoint(features), (path, features)

    # Cargo.lock records edges, not enabled features. Both wrappers and p2p
    # use futures-lite and zbus. Linux CI checks Cargo's resolved features.
    packages = tomllib.loads((REPO_ROOT / "Cargo.lock").read_text())["package"]
    for name in guarded:
        assert sum(package["name"] == name for package in packages) == 1
        consumers = {
            package["name"]
            for package in packages
            if any(dep.split()[0] == name for dep in package.get("dependencies", []))
        }
        assert consumers == {"sky-cua-linux"}, (name, consumers)


def test_crate_external_dependencies_are_workspace_managed() -> None:
    violations: list[str] = []
    for manifest_path in sorted((REPO_ROOT / "crates").glob("*/Cargo.toml")):
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        rel = manifest_path.relative_to(REPO_ROOT)
        for section, table in _iter_manifest_dependency_tables(manifest):
            for name, spec in sorted(table.items()):
                if isinstance(spec, dict) and (spec.get("workspace") is True or "path" in spec):
                    continue
                violations.append(f"{rel} [{section}] {name} = {spec!r}")
    assert not violations, (
        "External crate dependencies must be declared in root Cargo.toml [workspace.dependencies] "
        "and referenced via `{name}.workspace = true`:\n" + "\n".join(violations)
    )


def test_workspace_dependencies_are_referenced_by_member_crates() -> None:
    root = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    declared = set(root["workspace"]["dependencies"].keys())
    referenced: set[str] = set()
    for manifest_path in sorted((REPO_ROOT / "crates").glob("*/Cargo.toml")):
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        for _, table in _iter_manifest_dependency_tables(manifest):
            for name, spec in table.items():
                if isinstance(spec, dict) and spec.get("workspace") is True:
                    referenced.add(name)
    unused = sorted(declared - referenced)
    assert not unused, (
        "Root Cargo.toml [workspace.dependencies] entries are not used by any member crate; "
        f"remove them: {unused}"
    )


def test_crate_dependencies_are_referenced_in_crate_source() -> None:
    unused: list[str] = []
    for manifest_path in sorted((REPO_ROOT / "crates").glob("*/Cargo.toml")):
        crate_dir = manifest_path.parent
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        rel = manifest_path.relative_to(REPO_ROOT)
        source_text = "\n".join(
            rs_file.read_text(encoding="utf-8", errors="ignore")
            for rs_file in crate_dir.rglob("*.rs")
        )
        for section, table in _iter_manifest_dependency_tables(manifest):
            for name in sorted(table):
                ident = name.replace("-", "_")
                if not re.search(rf"\b{re.escape(ident)}\b", source_text):
                    unused.append(f"{rel} [{section}] {name}")
    assert not unused, (
        "Crate manifest dependencies have no source reference in their crate; "
        "remove unused entries from Cargo.toml:\n" + "\n".join(unused)
    )


def test_platform_contracts_are_backend_independent() -> None:
    root = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text())
    manifest = tomllib.loads((REPO_ROOT / "crates/sky-cua-platform/Cargo.toml").read_text())
    # Resolve aliases too, including dependencies activated only on another OS.
    forbidden = (
        "sky-cua",
        "x11rb",
        "ashpd",
        "atspi",
        "gstreamer",
        "x11",
        "xcb",
        "wayland",
        "kwin",
        "windows",
        "objc2",
        "core-graphics",
        "image",
        "webp",
    )
    for section, table in _iter_manifest_dependency_tables(manifest):
        for name, spec in table.items():
            if isinstance(spec, dict) and spec.get("workspace"):
                spec = root["workspace"]["dependencies"][name]
            package = spec.get("package", name) if isinstance(spec, dict) else name
            assert not any(package == key or package.startswith(key + "-") for key in forbidden), (
                section,
                name,
                package,
            )


def test_macos_geometry_and_accessibility_boundaries() -> None:
    # CoreGraphics uses top-left global coordinates. AppKit geometry is bottom-left.
    # Direct AX IPC can block, so keep raw element access inside the AX crate.
    crates = REPO_ROOT / "crates"
    sources = [
        path
        for crate in ("sky-cua-macos-core", "sky-cua-ax", "sky-cua-macos")
        for path in (crates / crate / "src").rglob("*.rs")
    ]
    assert {path.relative_to(crates).parts[0] for path in sources} == {
        "sky-cua-macos-core",
        "sky-cua-ax",
        "sky-cua-macos",
    }
    for path in sources:
        relative = path.relative_to(crates)
        if path.name == "tests.rs" or path.stem.endswith("_tests"):
            continue
        code = re.sub(r"//[^\n]*|/\*.*?\*/", "", path.read_text(), flags=re.DOTALL)
        assert not re.search(r"\b(?:NSScreen|NSWindow)\b", code), relative
        if relative.parts[0] != "sky-cua-ax":
            assert not re.search(r"\bAXUIElement\w*\b", code), relative
