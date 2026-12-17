"""Cross-platform Darwin release verification with synthetic native executables."""

from __future__ import annotations

import ast
import hashlib
import json
import shutil
import subprocess
import tarfile
from pathlib import Path
from typing import Any

import pytest

import standalone_release as standalone
import verify_darwin_release as verify
from _artifact_helpers import canonical_json_bytes, sha256_file
from _cua_fixture import write_cua_node
from _cua_node_tree import _file_manifest, _tree_hash
from test_darwin_packaging import configure_darwin, make_desktop_core

TAG = f"standalone-v{standalone.PRODUCT_VERSION}"
JS = "lib/node_modules/@heliasar/sky-cua/dist/index.js"


def _write(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value))


def _seal(root: Path) -> None:
    """Refresh all package checksums, including the attestation, as a dirty build would."""
    proof = json.loads((root / verify.ATTESTATION).read_bytes())
    proof["source_inventory_sha256"] = hashlib.sha256(
        canonical_json_bytes(proof["source_inventory"])
    ).hexdigest()
    _write(root / verify.ATTESTATION, proof)
    manifest = json.loads((root / "manifest.json").read_bytes())
    for item in manifest["checksums"]["files"]:
        path = root / item["path"]
        item.update(sha256=sha256_file(path), size_bytes=path.stat().st_size)
    hashes = manifest["checksums"]["lock_hashes"]
    hashes["runtime_lock_sha256"] = sha256_file(root / "share/locks/runtime-lock.json")
    hashes["native_assets_lock_sha256"] = sha256_file(root / "share/locks/native-assets.lock.json")
    _write(root / "manifest.json", manifest)
    _write(root / "RELEASE.json", standalone._desktop_manifest(root))


@pytest.fixture(scope="module")
def base_payload(tmp_path_factory: pytest.TempPathFactory) -> Path:
    root = tmp_path_factory.mktemp("base-release")
    with pytest.MonkeyPatch.context() as patch:
        core = make_desktop_core(root, patch)
        return _build_payload(root, core)


@pytest.fixture
def payload(base_payload: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    configure_darwin(monkeypatch)
    repo = shutil.copytree(base_payload.parent / "producer", tmp_path / "producer", symlinks=True)
    monkeypatch.setattr(verify, "REPO_ROOT", repo)
    return shutil.copytree(base_payload, tmp_path / verify.PACKAGE, symlinks=True)


def _build_payload(tmp_path: Path, desktop_core: Path) -> Path:
    component = write_cua_node(tmp_path / "node", verify.DARWIN_ARM64)
    shutil.copyfile(
        desktop_core / "browser/browser-client.mjs",
        component / "lib/node_modules/@heliasar/browser-use/build/browser-client.mjs",
    )

    def pin(relative: str) -> dict[str, Any]:
        path = component / relative
        if path.is_dir():
            return {
                "destination": relative,
                "sha256_scope": "tree-manifest",
                "sha256": _tree_hash(path)[0],
            }
        return {"destination": relative, "sha256_scope": "artifact", "sha256": sha256_file(path)}

    for name in ("npm", "corepack"):
        _write(component / f"lib/node_modules/{name}/package.json", {})
    repo = tmp_path / "producer"
    for name in ("runtime-lock.json", "native-assets.lock.json"):
        path = component / "share/locks" / name
        lock = json.loads(path.read_bytes())
        lock.update(release_ready=True, release_blockers=[])
        if name == "runtime-lock.json":
            lock.update(
                node=pin("bin/node"),
                npm=pin("lib/node_modules/npm"),
                corepack=pin("lib/node_modules/corepack"),
                packages=[
                    pin(f"lib/node_modules/@heliasar/{p}") for p in ("sky-cua", "browser-use")
                ],
                outputs=[pin("bin/node_repl"), pin("lib/node_repl/cli.js")],
            )
        else:
            lock["assets"] = [pin("lib/node_modules/package"), pin("share/playwright")]
        _write(path, lock)
        _write(repo / "runtime/cua-node" / verify.DARWIN_ARM64 / name, lock)
    source = repo / "packages/sky-cua-js/src/index.ts"
    _write(source, "original source")
    inventory = _file_manifest(repo)
    for entry in _file_manifest(component):
        name = str(entry["path"])
        for prefix, destination in verify.GENERATED.items():
            if name.startswith(prefix):
                inventory.append({**entry, "path": destination + name[len(prefix) :]})
    for relative in verify.COPIED:
        src = verify.REPO_ROOT / relative
        dst = repo / relative
        dst.parent.mkdir(parents=True, exist_ok=True)
        if src.is_dir():
            shutil.copytree(src, dst)
        else:
            shutil.copyfile(src, dst)

    # QA inputs that only Git records. The package never contains them.
    (repo / verify.ADAPTER).write_text(
        'stage = ["target/macos-qa", "Cargo.toml", "scripts/effect_trace.py"]\n'
    )
    for name in (
        "Cargo.toml",
        "crates/service/main.rs",
        "scripts/effect_trace.py",
        "scripts/macos_desktop_smoke.py",
        "scripts/macos_qa/probes.py",
        "scripts/macos_qa/sequence.py",
    ):
        _write(repo / name, name)

    def git(*args: str) -> str:
        return subprocess.check_output(
            ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", *args],
            cwd=repo,
            text=True,
        ).strip()

    git("init", "-q")
    git("add", "-f", ".")
    revision = git("commit-tree", git("write-tree"), "-m", "fixture")
    git("update-ref", "refs/tags/" + TAG, revision)
    source.write_text("uncommitted source")

    _write(
        component / verify.ATTESTATION,
        {"producer_commit": revision, "release_eligible": True, "source_inventory": inventory},
    )
    _write(
        component / "manifest.json",
        {
            "target": verify.DARWIN_ARM64,
            "runtime_name": "cua_node",
            "source": {"producer_commit": revision, "producer": "sky-cua"},
            "checksums": {
                "algorithm": "sha256",
                "files": _file_manifest(component, excluded={"manifest.json"}),
                "lock_hashes": {},
            },
        },
    )
    root = tmp_path / verify.PACKAGE
    standalone.assemble_payload(root, core_root=desktop_core, cua_node_root=component)
    _seal(root)
    return root


def _check(
    payload: Path,
    capsys: pytest.CaptureFixture[str],
    *,
    error: str | None = None,
    expected: str = TAG,
) -> None:
    archive = payload.parent / "test.tar.gz"
    with tarfile.open(archive, "w:gz", format=tarfile.PAX_FORMAT, compresslevel=1) as tar:
        tar.add(payload, arcname=payload.name)
    capsys.readouterr()
    code = verify.main(["--archive", str(archive), "--expected", expected])
    output = capsys.readouterr().out
    assert str(payload.parent) not in output
    report = json.loads(output)
    assert code == int(error is not None), report
    if error:
        assert error in report["first_mismatch"]


def test_upgrade_reinstall_and_receipts(
    payload: Path, capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    home = tmp_path / "home"
    installed = write_cua_node(home / ".local/share/sky-cua", verify.DARWIN_ARM64)
    _write(installed / "skills/custom/SKILL.md", "keep")
    _write(installed / "notes", "personal")
    archive = tmp_path / "test.tar.gz"
    standalone._archive_payload(payload, archive)
    guest = tmp_path / "guest.json"
    revision = verify._revision(TAG)
    _write(
        guest,
        {"producer_commit": revision, "sha256": sha256_file(archive), "release_eligible": True},
    )
    args = [
        "--archive",
        str(archive),
        "--expected",
        revision,
        "--installed-root",
        str(installed),
        "--receipt",
        str(guest),
    ]
    report = {}
    for _ in range(2):
        standalone.install_payload(payload, home=home, env={})
        capsys.readouterr()
        assert verify.main(args) == 0
        report = json.loads(capsys.readouterr().out)
        assert report["package_files"] == report["installed_files"] == len(_file_manifest(payload))
        assert (installed / "notes").read_text() == '"personal"'
        assert (installed / "skills/custom/SKILL.md").read_text() == '"keep"'
    for field in ("sha256", "producer_commit", "release_eligible", "service_sha256"):
        _write(guest, {**report, field: "wrong"})
        assert verify.main(args) == 1
        assert field in json.loads(capsys.readouterr().out)["first_mismatch"]
    _write(guest, report)
    finder = installed / "bin/runtimes/darwin-arm64/.DS_Store"
    _write(finder, "Finder metadata")
    assert verify.main(args) == 0
    assert json.loads(capsys.readouterr().out)["installed_files"] == report["installed_files"]
    finder.chmod(0o755)
    assert verify.main(args) == 1
    assert finder.name in json.loads(capsys.readouterr().out)["first_mismatch"]
    finder.unlink()
    finder.symlink_to(installed / "notes")
    assert verify.main(args) == 1
    assert finder.name in json.loads(capsys.readouterr().out)["first_mismatch"]
    finder.unlink()
    for name in ("scripts/stale.py", "skills/browser-use/extra"):
        _write(installed / name, "unexpected")
        assert verify.main(args) == 1
        assert name in json.loads(capsys.readouterr().out)["first_mismatch"]
        (installed / name).unlink()
    target = installed / JS
    target.write_bytes(b"X" + target.read_bytes()[1:])
    assert verify.main(args) == 1
    assert JS in json.loads(capsys.readouterr().out)["first_mismatch"]
    target.unlink()
    assert verify.main(args) == 1
    assert "missing" in json.loads(capsys.readouterr().out)["first_mismatch"]


@pytest.mark.parametrize(
    ("damage", "error"),
    [
        ("dirty", "release_eligible"),
        ("source", "source inventory mismatch"),
        ("omission", "source inventory missing"),
        ("duplicate", "duplicate inventory entry"),
        ("revision", "producer_commit"),
        ("runtime-lock.json", "Git lock mismatch"),
        ("native-assets.lock.json", "Git lock mismatch"),
        (JS, "component mismatch"),
        ("skills/browser-use/SKILL.md", "Git payload mismatch"),
        ("scripts/stale.py", "unexpected"),
        ("bin/runtimes/darwin-arm64/.DS_Store", "unexpected"),
        ("missing", "resources/app-instructions/index.json"),
    ],
)
def test_release_only_rejects_mixed_inputs(
    payload: Path, capsys: pytest.CaptureFixture[str], damage: str, error: str
) -> None:
    proof = json.loads((payload / verify.ATTESTATION).read_bytes())
    inventory = proof["source_inventory"]
    if damage == "dirty":
        proof["release_eligible"] = False
    elif damage == "revision":
        proof["producer_commit"] = "0" * 40
    elif damage == "source":
        inventory[0]["sha256"] = "0" * 64
    elif damage == "omission":
        inventory.pop()
    elif damage == "duplicate":
        inventory.append(inventory[0])
    elif damage.endswith(".json"):
        lock = payload / "share/locks" / damage
        lock.write_bytes(lock.read_bytes() + b" ")
    elif damage == "missing":
        (payload / "resources/app-instructions/index.json").unlink()
    else:
        _write(payload / damage, "swapped")
    _write(payload / verify.ATTESTATION, proof)
    _seal(payload)
    if damage != "missing":
        standalone.validate_payload(payload)
    _check(payload, capsys, error=error)


def test_archive_and_revision_boundaries(payload: Path, capsys: pytest.CaptureFixture[str]) -> None:
    _check(payload, capsys)
    _check(payload, capsys, expected="HEAD", error="full commit SHA")
    _check(payload, capsys, expected="f" * 40, error="cannot read expected revision")
    for key in ("target", "version"):
        release = json.loads((payload / "RELEASE.json").read_bytes())
        _write(payload / "RELEASE.json", {**release, key: "debug"})
        _check(payload, capsys, error=f"RELEASE.json {key}")
        _write(payload / "RELEASE.json", release)
    (payload / "bad").symlink_to("install.py")
    _check(payload, capsys, error="unsafe archive")


def _parts(root: Path) -> dict[str, Any]:
    files = {str(p.relative_to(root)): p for p in root.rglob("*") if p.is_file()}
    modes = {f"{verify.PACKAGE}/{name}": p.stat().st_mode & 0o777 for name, p in files.items()}
    return verify._components(root, set(files), modes)


def test_report_classifies_every_file_and_records_qa_inputs(
    payload: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    archive = payload.parent / "test.tar.gz"
    standalone._archive_payload(payload, archive)
    capsys.readouterr()
    reports = []
    for _ in range(2):
        assert verify.main(["--archive", str(archive), "--expected", TAG]) == 0
        reports.append(json.loads(capsys.readouterr().out))
    assert reports[0] == reports[1]
    report = reports[0]
    assert report["components"].keys() == verify.COMPONENTS.keys()
    assert len(set(report["components"].values())) == len(verify.COMPONENTS)
    assert report["unclassified_files"] == []
    assert report["harness"].keys() == {
        verify.ADAPTER,
        "Cargo.toml",
        "scripts/effect_trace.py",
        "scripts/macos_desktop_smoke.py",
        "scripts/macos_qa/probes.py",
        "scripts/macos_qa/sequence.py",
    }
    assert report["sources"].keys() == {"Cargo.toml", "crates"}


RUNTIMES = f"bin/runtimes/{verify.DARWIN_ARM64}"


@pytest.mark.parametrize(
    ("path", "component"),
    [
        (verify.SERVICE, "rust_service"),
        (f"{RUNTIMES}/sky-cua-client", "rust_client"),
        (f"{RUNTIMES}/sky-cua-overlay-host", "rust_overlay_host"),
        ("bin/node", "cua_node"),
        ("bin/node_repl", "cua_node"),
        ("lib/node_repl/cli.js", "cua_node"),
        ("lib/node_modules/package/addon.node", "cua_node"),
        ("share/locks/native-assets.lock.json", "cua_node"),
        ("browser/browser-client.mjs", "browser_client"),
        ("lib/node_modules/@heliasar/browser-use/build/browser-client.mjs", "browser_client"),
        (JS, "sky_cua_js"),
        ("skills/browser-use/SKILL.md", "skills"),
        ("install.py", "installer"),
        ("resources/app-instructions/index.json", "installer"),
    ],
)
def test_one_changed_file_changes_only_its_component(
    payload: Path, path: str, component: str
) -> None:
    before = _parts(payload)
    target = payload / path
    target.parent.mkdir(parents=True, exist_ok=True)
    content = target.read_bytes() if target.exists() else b""
    target.write_bytes(content + b" ")
    after = _parts(payload)
    assert after["unclassified_files"] == []
    assert verify._changes(before["components"], after["components"]) == [component]

    # The mode is part of the file. It decides whether a runtime can start.
    target.write_bytes(content)
    original = _parts(payload)
    target.chmod(target.stat().st_mode ^ 0o100)
    changed = verify._changes(original["components"], _parts(payload)["components"])
    assert changed == [component]


def test_release_metadata_and_first_party_pins_change_no_component(payload: Path) -> None:
    before = _parts(payload)
    for path in verify.DERIVED:
        _write(payload / path, "rebuilt")
    version = payload / str(verify.VERSION_PATH)
    version.write_text(version.read_text().replace(f'"{standalone.PRODUCT_VERSION}"', '"999.0.0"'))
    lock_path = payload / verify.RUNTIME_LOCK
    lock = json.loads(lock_path.read_bytes())
    assert {Path(item["destination"]).name for item in lock["packages"]} == {
        "sky-cua",
        "browser-use",
    }
    for item in lock["packages"]:
        item["sha256"] = "0" * 64
    _write(lock_path, lock)
    assert _parts(payload) == before

    # Every other pin describes the Node runtime itself.
    lock["node"]["sha256"] = "0" * 64
    _write(lock_path, lock)
    version.write_text(version.read_text() + "# other edit\n")
    changed = verify._changes(before["components"], _parts(payload)["components"])
    assert changed == ["cua_node", "installer"]


def test_unknown_files_are_reported_rather_than_hidden(payload: Path) -> None:
    _write(payload / "bin/new-helper", "unknown")
    _write(payload / "plugins/extra.json", "unknown")
    assert _parts(payload)["unclassified_files"] == ["bin/new-helper", "plugins/extra.json"]


def _imports(node: ast.AST) -> set[str]:
    if isinstance(node, ast.ImportFrom) and node.module == "macos_qa":
        return {alias.name for alias in node.names}
    if isinstance(node, ast.ImportFrom) and node.module and node.module.startswith("macos_qa."):
        return {node.module.split(".")[1]}
    return set()


def _guarded_imports(node: ast.AST, guard: frozenset[str] | None) -> list[tuple[str, Any]]:
    """Each QA module the smoke runner imports, with the suite names that guard it."""
    found = [(name, guard) for name in _imports(node)]
    if isinstance(node, ast.If):
        names = {
            item.value
            for item in ast.walk(node.test)
            if isinstance(item, ast.Constant) and isinstance(item.value, str)
        }
        if ast.unparse(node.test) == "args.phase":
            names = {"panel-recovery"}  # The runner rejects this option for any other suite.
        inverted = any(isinstance(item, (ast.NotIn, ast.NotEq)) for item in ast.walk(node.test))
        inner = None if inverted or not names else frozenset(names)
        for child in node.body:
            found += _guarded_imports(child, inner)
        for child in node.orelse:
            found += _guarded_imports(child, guard)
        return found
    for child in ast.iter_child_nodes(node):
        found += _guarded_imports(child, guard)
    return found


def test_owned_harness_files_are_loaded_by_no_other_suite() -> None:
    """A stale entry here would let a suite keep a receipt its own code has outgrown."""
    scripts = Path(verify.__file__).parent
    qa = scripts / "macos_qa"
    owners = verify.HARNESS_OWNERS
    for path, suites in owners.items():
        assert (scripts.parent / path).is_file(), path
        assert set(suites) <= verify.SUITES.keys(), path

    smoke = ast.parse((scripts / "macos_desktop_smoke.py").read_text())
    for name, guard in _guarded_imports(smoke, None):
        owned = owners.get(f"scripts/macos_qa/{name}.py")
        if owned is not None:
            assert guard is not None and guard <= set(owned), name
    for importer in qa.glob("*.py"):
        if importer.name == "run_wave.py":
            continue  # It runs on the Mac and never in a guest.
        loads = owners.get(f"scripts/macos_qa/{importer.name}")
        source = importer.read_text()
        used = {name for node in ast.walk(ast.parse(source)) for name in _imports(node)}
        # Pages and modules that a suite starts by file name.
        files = {Path(path).name for path in owners if not path.endswith((".py", ".swift"))}
        used_files = {f"{name}.py" for name in used} | {name for name in files if name in source}
        for name in used_files:
            owned = owners.get(f"scripts/macos_qa/{name}")
            if owned is not None and importer.name != name:
                assert loads is not None and set(loads) <= set(owned), (importer.name, name)
