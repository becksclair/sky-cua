"""License inventory, notices, SBOM, and provenance generation for cua_node."""

from __future__ import annotations

import hashlib
import json
import re
import shutil
from pathlib import Path
from typing import cast

from _artifact_helpers import (
    sha256_file,
)
from _cua_node_inputs import (
    BROWSER_VERSION,
    CANVAS_PACKAGE,
    CANVAS_PLATFORM,
    CANVAS_RECORDS,
    HOST_VERSION,
    INPUTS,
    LIBVIPS_PACKAGE,
    MIGRATION_COMMIT,
    NODE_VERSION,
    OFFICE_TOOLS_VERSION,
    SHARP_LIBVIPS_RECORDS,
    TARGET,
)
from _cua_node_packages import (
    _license_expression,
    _package_roots,
)
from _cua_node_tree import (
    AssemblyError,
    _canonical_json,
    _sha256_bytes,
    _tree_hash,
)
from _plugin_bundle import REPO_ROOT, remove_path


def _verify_production_inputs(root: Path) -> None:
    compliance = INPUTS / "compliance"
    packages = json.loads((INPUTS / "production/package-lock.json").read_bytes())["packages"]
    expected = {
        path: (path.split("node_modules/")[-1], entry["version"])
        for path, entry in packages.items()
        if path
    }
    expected["node_modules/@heliasar/browser-use"] = ("@heliasar/browser-use", BROWSER_VERSION)
    expected["node_modules/@heliasar/office-tools"] = (
        "@heliasar/office-tools",
        OFFICE_TOOLS_VERSION,
    )
    actual = {}
    for package in _package_roots(root / "lib/node_modules"):
        metadata = json.loads((package / "package.json").read_bytes())
        actual[package.relative_to(root / "lib").as_posix()] = (
            metadata["name"],
            metadata["version"],
        )
    for path in sorted(expected.keys() | actual.keys()):
        if expected.get(path) != actual.get(path):
            raise AssemblyError(
                f"production package drift at {path}: expected {expected.get(path)}, got {actual.get(path)}"
            )

    notices = json.loads((compliance / "notice-inventory.json").read_bytes())
    for entry in notices["entries"]:
        for relative, digest in entry.get("installed_sha256", {}).items():
            if sha256_file(root / relative) != digest:
                raise AssemblyError(f"installed notice drift: {relative}")

    offer_path = root / "licenses" / SHARP_LIBVIPS_RECORDS[0]
    artifact = json.loads(offer_path.read_bytes())["artifact"]
    library = Path(artifact["native_library_scope"]).relative_to("package")
    if (
        sha256_file(root / "lib/node_modules" / LIBVIPS_PACKAGE / library)
        != artifact["native_library_sha256"]
    ):
        raise AssemblyError("installed libvips does not match the reviewed source offer")

    canvas = root / "lib/node_modules" / CANVAS_PACKAGE
    evidence = json.loads((root / "licenses/canvas-1.2.1-evidence.json").read_bytes())
    if (
        sha256_file(canvas / "sbom.cdx.json") != evidence["sbom_sha256"]
        or sha256_file(canvas / f"skia.{CANVAS_PLATFORM}.node") != evidence["native_sha256"]
    ):
        raise AssemblyError("Canvas addon or publisher SBOM differs from clearance evidence")
    subject, *components = json.loads((canvas / "sbom.cdx.json").read_bytes())["components"]
    if {"alg": "SHA-256", "content": evidence["native_sha256"]} not in subject["hashes"]:
        raise AssemblyError("Canvas publisher SBOM does not cover the installed addon")
    offer = json.loads((root / "licenses/canvas-1.2.1-source-offer.json").read_bytes())
    if sorted((item["name"], item["version"]) for item in components) != sorted(
        (item["name"], item["version"]) for item in offer["components"]
    ):
        raise AssemblyError("Canvas source offer does not cover the publisher inventory")
    for relative, digest in evidence["records"].items():
        if sha256_file(root / "licenses" / relative) != digest:
            raise AssemblyError(f"Canvas compliance record drift: {relative}")


def _host_bundle_inventory(root: Path) -> list[dict[str, str]]:
    """Record packages embedded in cli.js that have no separate runtime package."""
    runtime = REPO_ROOT / "runtime/cua-node"
    build = json.loads((runtime / "out/host-inputs.json").read_bytes())
    inputs = build["outputs"]["./cli.js"]["inputs"]
    names = set()
    for path in inputs:
        if path.startswith("node_modules/"):
            if path.count("node_modules/") != 1:
                raise AssemblyError(f"unaccounted nested host dependency: {path}")
            names.add(path.split("/")[1])

    notices = json.loads((root / "licenses/notice-inventory.json").read_bytes())
    expected = {
        path.split("/")[2]: digest
        for entry in notices["entries"]
        for path, digest in entry.get("installed_sha256", {}).items()
        if path.startswith("licenses/host/")
    }
    # Acorn also ships as an installed runtime package with its own license.
    if names != {"acorn", *expected}:
        raise AssemblyError(f"host bundle does not match the reviewed notices: {sorted(names)}")
    policy = json.loads((runtime / "compliance/policy.json").read_bytes())
    components = {item["id"]: item for item in policy["components"]}
    inventory = []
    for name, digest in sorted(expected.items()):
        source = runtime / "node_modules" / name
        package = json.loads((source / "package.json").read_bytes())
        pin = components[name]
        if (
            package["name"] != name
            or package["version"] != pin["version"]
            or package["license"] != pin["license"]["spdx_expression"]
            or sha256_file(source / "LICENSE") != digest
        ):
            raise AssemblyError(f"host dependency or license drift: {name}")
        relative = f"licenses/host/{name}/LICENSE"
        (root / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / "LICENSE", root / relative)
        inventory.append(
            {
                "name": name,
                "version": pin["version"],
                "license": package["license"],
                "purl": pin["purl"],
                "license_file": relative,
                "license_sha256": digest,
            }
        )
    return inventory


def _generate_compliance(
    root: Path,
    *,
    producer_commit: str,
    browser_hash: str,
    migration_input: dict[str, object],
) -> None:
    modules = root / "lib" / "node_modules"
    package_roots = _package_roots(modules)
    if not package_roots:
        raise AssemblyError("compliance discovery found no shipped packages")
    notices_root = root / "licenses" / "packages"
    remove_path(notices_root)
    notices_root.mkdir(parents=True)
    inventory: list[dict[str, object]] = []
    accounted_package_paths: set[str] = set()
    for package_root in package_roots:
        package_path = package_root / "package.json"
        package = json.loads(package_path.read_text(encoding="utf-8"))
        name = package.get("name")
        version = package.get("version")
        if not isinstance(name, str) or not name or not isinstance(version, str) or not version:
            raise AssemblyError(f"compliance package identity is missing: {package_path}")
        package_relative = package_root.relative_to(root).as_posix()
        if package_relative in accounted_package_paths:
            raise AssemblyError(f"duplicate compliance package path: {package_relative}")
        accounted_package_paths.add(package_relative)
        license_files = sorted(
            path
            for path in package_root.iterdir()
            if path.is_file()
            and re.fullmatch(
                r"(?i)(?:licen[cs]e|copying|notice|thirdpartynotices)(?:[-._][A-Za-z0-9._-]+)?",
                path.name,
            )
        )
        path_suffix = hashlib.sha256(package_relative.encode()).hexdigest()[:12]
        destination = notices_root / (name.replace("@", "").replace("/", "--") + "--" + path_suffix)
        destination.mkdir(parents=True)
        relative_files: list[str] = []
        for source in license_files:
            target = destination / source.name
            shutil.copy2(source, target)
            relative_files.append(target.relative_to(root).as_posix())
        if not relative_files:
            bound_records = {
                LIBVIPS_PACKAGE: [f"licenses/{relative}" for relative in SHARP_LIBVIPS_RECORDS],
                CANVAS_PACKAGE: [f"licenses/{relative}" for relative in CANVAS_RECORDS],
            }.get(name, [])
            for relative in bound_records:
                if not (root / relative).is_file():
                    raise AssemblyError(f"compliance record is missing: {relative}")
            relative_files.extend(bound_records)
        expression = _license_expression(package.get("license"))
        if name.startswith("@heliasar/"):
            expression = "LicenseRef-Heliasar-Proprietary"
        # This bundled npm dependency omits package.json license metadata.
        if (
            name == "qrcode-terminal"
            and version == "0.12.0"
            and sha256_file(package_root / "LICENSE")
            == "b3c7a2fadb2515b8106eae58439a4b9c0581a4eaa88d6a265701f8d4dd7dadb8"
        ):
            expression = "Apache-2.0"
        if not relative_files:
            if expression == "NOASSERTION":
                raise AssemblyError(f"compliance package has no declared license: {name}")
            license_text = (
                REPO_ROOT / "resources" / "release" / "license-texts" / f"{expression}.txt"
            )
            if not license_text.is_file() or license_text.is_symlink():
                raise AssemblyError(f"canonical declared license text is missing: {expression}")
            license_target = destination / f"SPDX-{expression}.txt"
            shutil.copy2(license_text, license_target)
            relative_files.append(license_target.relative_to(root).as_posix())
            declared_record = destination / "DECLARED-LICENSE.json"
            declared_record.write_bytes(
                _canonical_json(
                    {
                        "schema_version": 1,
                        "record_kind": "publisher-declared-license",
                        "name": name,
                        "version": version,
                        "license_expression": expression,
                        "package_json_sha256": sha256_file(package_path),
                        "package_path": package_relative,
                    }
                )
            )
            relative_files.append(declared_record.relative_to(root).as_posix())
        inventory.append(
            {
                "name": name,
                "version": version,
                "package_path": package_relative,
                "license": expression,
                "license_files": relative_files,
                "license_file_sha256s": {
                    relative: sha256_file(root / relative) for relative in relative_files
                },
                "package_tree_sha256": _tree_hash(package_root)[0],
            }
        )
    inventory.sort(key=lambda item: (cast(str, item["name"]), cast(str, item["package_path"])))
    if accounted_package_paths != {path.relative_to(root).as_posix() for path in package_roots}:
        raise AssemblyError("compliance inventory does not cover every shipped package root")
    host_packages = _host_bundle_inventory(root)
    (root / "licenses" / "LICENSES.json").write_bytes(
        _canonical_json({"schema_version": 1, "packages": inventory, "host_bundle": host_packages})
    )
    notices = [
        "# cua_node third-party notices",
        "",
        "This inventory is generated from the exact assembled package trees. Exact package license/notice files are copied under `licenses/packages/`; when a publisher omits license text, the package declaration and canonical SPDX text are both bound there.",
        "",
    ]
    notices.extend(
        f"- {item['name']} {item['version']}: {item['license']} ({', '.join(cast(list[str], item['license_files']))})"
        for item in inventory
    )
    notices.extend(["", "## Embedded in lib/node_repl/cli.js", "", "Acorn is also listed above."])
    notices.extend(
        f"- {item['name']} {item['version']}: {item['license']} ({item['license_file']})"
        for item in host_packages
    )
    notices.extend(
        [
            "",
            "Native Canvas and libvips source offers and evidence are bundled beside this file. Node.js license text is `Node.js-LICENSE.txt`. Tesseract data terms are in `notices/tessdata.LICENSE`. See `notice-inventory.json` for hashes of installed notices, including Playwright and PDF.js sidecars. Playwright uses a system Chrome-family browser; no browser or FFmpeg download is bundled.",
            "",
        ]
    )
    (root / "licenses" / "THIRD_PARTY_NOTICES.md").write_text("\n".join(notices), encoding="utf-8")
    components = [
        {
            "type": "library",
            "name": item["name"],
            "version": item["version"],
            "licenses": [{"expression": item["license"]}],
            "hashes": [{"alg": "SHA-256", "content": item["package_tree_sha256"]}],
            "properties": [{"name": "sky-cua:provenance-status", "value": "verified"}],
        }
        for item in inventory
    ]
    components.extend(
        {
            "type": "library",
            "name": item["name"],
            "version": item["version"],
            "purl": item["purl"],
            "licenses": [{"expression": item["license"]}],
            "properties": [
                {"name": "sky-cua:embedded-in", "value": "lib/node_repl/cli.js"},
                {"name": "sky-cua:license-path", "value": item["license_file"]},
                {"name": "sky-cua:license-sha256", "value": item["license_sha256"]},
            ],
        }
        for item in host_packages
    )
    for name, version, path, license_path in (
        ("Node.js", NODE_VERSION, "bin/node", "licenses/Node.js-LICENSE.txt"),
        ("cua_node host/kernel", HOST_VERSION, "lib/node_repl/cli.js", None),
        ("Tesseract English traineddata", "4.1.0", "share/tessdata/eng.traineddata", None),
        ("Tesseract OSD traineddata", "4.1.0", "share/tessdata/osd.traineddata", None),
    ):
        component: dict[str, object] = {
            "type": "file",
            "name": name,
            "version": version,
            "hashes": [{"alg": "SHA-256", "content": sha256_file(root / path)}],
            "properties": [{"name": "sky-cua:provenance-status", "value": "verified"}],
        }
        component["licenses"] = [{"expression": "Apache-2.0"}]
        if license_path is not None:
            component["licenses"] = [{"license": {"name": "Node.js bundled license notices"}}]
            component["properties"].extend(
                [
                    {"name": "sky-cua:license-path", "value": license_path},
                    {"name": "sky-cua:license-sha256", "value": sha256_file(root / license_path)},
                ]
            )
        components.append(component)
    for name, version, path, license_expression, license_paths in (
        (
            "PDF.js cmaps",
            "6.5.438",
            "share/pdfjs/cmaps",
            "BSD-3-Clause",
            ("share/pdfjs/cmaps/LICENSE",),
        ),
        (
            "PDF.js standard fonts",
            "6.5.438",
            "share/pdfjs/standard_fonts",
            "BSD-3-Clause AND OFL-1.1",
            (
                "share/pdfjs/standard_fonts/LICENSE_FOXIT",
                "share/pdfjs/standard_fonts/LICENSE_LIBERATION",
            ),
        ),
    ):
        tree_sha256, tree_size, tree_files = _tree_hash(root / path)
        properties = [
            {"name": "sky-cua:provenance-status", "value": "verified"},
            {"name": "sky-cua:path", "value": path},
            {"name": "sky-cua:tree-size", "value": str(tree_size)},
            {"name": "sky-cua:file-count", "value": str(tree_files)},
        ]
        for index, license_path in enumerate(license_paths):
            properties.extend(
                [
                    {"name": f"sky-cua:license:{index}:path", "value": license_path},
                    {
                        "name": f"sky-cua:license:{index}:sha256",
                        "value": sha256_file(root / license_path),
                    },
                ]
            )
        components.append(
            {
                "type": "data",
                "name": name,
                "version": version,
                "hashes": [{"alg": "SHA-256", "content": tree_sha256}],
                "licenses": [{"expression": license_expression}],
                "properties": properties,
            }
        )
    components.sort(key=lambda item: (cast(str, item["name"]), cast(str, item["version"])))
    serial_digest = hashlib.sha256(_canonical_json(components)).hexdigest()
    sbom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "serialNumber": f"urn:uuid:{serial_digest[:8]}-{serial_digest[8:12]}-{serial_digest[12:16]}-{serial_digest[16:20]}-{serial_digest[20:32]}",
        "version": 1,
        "metadata": {
            "component": {
                "type": "application",
                "name": "sky-cua cua_node",
                "version": HOST_VERSION,
            },
            "properties": [
                {"name": "sky-cua:producer-commit", "value": producer_commit},
                {"name": "sky-cua:component-status", "value": "verified-candidate"},
                {"name": "sky-cua:browser-sha256", "value": browser_hash},
            ],
        },
        "components": components,
    }
    (root / "sbom.cdx.json").write_bytes(_canonical_json(sbom))
    provenance = {
        "schema_version": 1,
        "producer": "sky-cua",
        "producer_commit": producer_commit,
        "target": TARGET,
        "migration_evidence": {"codex_desktop_commit": MIGRATION_COMMIT},
        "canonical_browser_sha256": browser_hash,
        "migration_input": migration_input,
        "host_inventory_sha256": _sha256_bytes(_canonical_json(host_packages)),
        "package_inventory_sha256": _sha256_bytes(_canonical_json(inventory)),
        "absolute_checkout_paths": {
            "embedded_native_build_debug_metadata": True,
            "runtime_path_dependencies": False,
        },
    }
    (root / "licenses" / "PROVENANCE.json").write_bytes(_canonical_json(provenance))
