"""A Darwin release may reuse its parent's guest test only if nothing but the version changed."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any, NamedTuple

import pytest

import standalone_release as standalone
import verify_darwin_release as verify
from _artifact_helpers import sha256_file
from _standalone_release_command import VERSION_PATH, parse_stable_version
from test_verify_darwin_release import _seal, _write
from test_verify_darwin_release import base_payload as base_payload
from test_verify_darwin_release import payload as payload

MAJOR, MINOR, PATCH = parse_stable_version(standalone.PRODUCT_VERSION)
VERSION = f"{MAJOR}.{MINOR}.{PATCH + 1}"
TAG = f"standalone-v{VERSION}"
PROVENANCE = "licenses/PROVENANCE.json"
SBOM = "sbom.cdx.json"
HARNESS = "scripts/live_desktop_smoke.py"
CHANGED = {
    verify.ATTESTATION,
    PROVENANCE,
    SBOM,
    "manifest.json",
    "RELEASE.json",
    str(VERSION_PATH),
}


class Candidate(NamedTuple):
    revision: str
    archive: Path
    receipt: Path


def _git(*args: str) -> str:
    return subprocess.check_output(
        ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", *args],
        cwd=verify.REPO_ROOT,
        text=True,
    ).strip()


def _commit(*parents: str) -> str:
    links = [value for parent in parents for value in ("-p", parent)]
    return _git("commit-tree", _git("write-tree"), *links, "-m", "fixture")


def _replace(path: Path, old: str, new: str) -> None:
    text = path.read_text()
    assert text.count(old) == 1, path
    path.write_text(text.replace(old, new))


def _edit(path: Path, **fields: Any) -> None:
    _write(path, {**json.loads(path.read_bytes()), **fields})


def _reseal(root: Path) -> None:
    """Make the released package internally consistent, as a real rebuild would."""
    _seal(root)
    _edit(root / "RELEASE.json", version=VERSION)


def _hashes(root: Path) -> dict[str, str]:
    return {str(p.relative_to(root)): sha256_file(p) for p in root.rglob("*") if p.is_file()}


@pytest.fixture
def candidate(payload: Path, tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> Candidate:
    """Archive the release's parent and keep the receipt its verification printed."""
    revision = verify._revision(f"standalone-v{standalone.PRODUCT_VERSION}")
    _write(payload / PROVENANCE, {"producer": "sky-cua", "producer_commit": revision})
    properties = [{"name": "sky-cua:producer-commit", "value": revision}]
    _write(payload / SBOM, {"bomFormat": "CycloneDX", "metadata": {"properties": properties}})
    manifest = json.loads((payload / "manifest.json").read_bytes())
    manifest["checksums"]["files"].append({"path": PROVENANCE})
    _write(payload / "manifest.json", manifest)
    tested = Candidate(revision, tmp_path / "candidate.tar.gz", tmp_path / "guest.json")
    _test_candidate(payload, tested, capsys)
    return tested


def _test_candidate(
    payload: Path, candidate: Candidate, capsys: pytest.CaptureFixture[str]
) -> None:
    _seal(payload)
    standalone._archive_payload(payload, candidate.archive)
    capsys.readouterr()
    args = ["--archive", str(candidate.archive), "--expected", candidate.revision]
    assert verify.main(args) == 0
    candidate.receipt.write_text(capsys.readouterr().out)


def _release(payload: Path, candidate: Candidate, *parents: str, extra: str = "") -> None:
    """Tag a version commit, then rebuild the candidate package from it."""
    for root in (verify.REPO_ROOT, payload):
        path = root / VERSION_PATH
        _replace(path, f'"{standalone.PRODUCT_VERSION}"', f'"{VERSION}"')
        path.write_text(path.read_text() + extra)
    _git("add", "-f", str(VERSION_PATH))
    revision = _commit(*(parents or (candidate.revision,)))
    _git("tag", "--no-sign", "-a", TAG, revision, "-m", "fixture")
    for name in (verify.ATTESTATION, PROVENANCE, SBOM, "manifest.json"):
        _replace(payload / name, candidate.revision, revision)
    _reseal(payload)


def _compare(
    payload: Path,
    candidate: Candidate,
    capsys: pytest.CaptureFixture[str],
    *,
    error: str | None = None,
    receipts: list[Path] | None = None,
    expected: str = TAG,
) -> dict[str, Any]:
    released = payload.parent / "released.tar.gz"
    standalone._archive_payload(payload, released)
    args = ["--archive", str(released), "--expected", expected]
    capsys.readouterr()
    # The release must pass alone, so a rejection below can only come from the comparison.
    assert verify.main(args) == 0, capsys.readouterr().out
    capsys.readouterr()

    args += ["--candidate-archive", str(candidate.archive)]
    for receipt in [candidate.receipt] if receipts is None else receipts:
        args += ["--candidate-receipt", str(receipt)]
    code = verify.main(args)
    output = capsys.readouterr().out
    assert str(payload.parent) not in output
    report = json.loads(output)
    assert code == int(error is not None), report
    if error is not None:
        assert error in report["first_mismatch"]
        assert "candidate_comparison" not in report
    return report


def test_version_only_release_reuses_candidate_evidence(
    payload: Path, candidate: Candidate, capsys: pytest.CaptureFixture[str]
) -> None:
    before = _hashes(payload)
    _release(payload, candidate)
    after = _hashes(payload)

    report = _compare(payload, candidate, capsys)
    comparison = report["candidate_comparison"]
    assert comparison["candidate"]["sha256"] == sha256_file(candidate.archive)
    assert comparison["candidate"]["producer_commit"] == candidate.revision
    assert report["producer_commit"] == verify._revision(TAG) != candidate.revision
    # Compare with hashes taken outside the verifier.
    changed = {name: [before[name], after[name]] for name in before if before[name] != after[name]}
    assert changed.keys() == CHANGED
    assert comparison["metadata_sha256_before_after"] == changed
    identical = {name: digest for name, digest in before.items() if name not in changed}
    assert comparison["identical_sha256"] == identical
    assert comparison["identical_files"] == len(identical)

    suites = report["component_comparison"]
    assert suites["baseline_sha256"] == sha256_file(candidate.archive)
    assert suites["unchanged_components"] == sorted(verify.COMPONENTS)
    assert suites["changed_components"] == suites["changed_harness"] == []
    assert suites["changed_sources"] == []
    assert suites["required_suites"].keys() == set(verify.ALWAYS_FRESH)
    assert set(suites["reusable_suites"]) == verify.SUITES.keys() - set(verify.ALWAYS_FRESH)


def test_candidate_needs_its_own_receipt_and_a_release_tag(
    payload: Path, candidate: Candidate, capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    _release(payload, candidate)
    _compare(payload, candidate, capsys, receipts=[], error="candidate receipt")
    _compare(payload, candidate, capsys, expected=verify._revision(TAG), error="release tag")

    guest = json.loads(candidate.receipt.read_bytes())
    foreign = tmp_path / "foreign.json"
    # A guest receipt from another build of the same commit, then from another commit.
    for field, value in (("sha256", "0" * 64), ("producer_commit", verify._revision(TAG))):
        _write(foreign, {**guest, field: value})
        receipts = [candidate.receipt, foreign]
        _compare(
            payload, candidate, capsys, receipts=receipts, error=f"receipt 2 mismatch: {field}"
        )


def test_candidate_sbom_must_name_its_producer(
    payload: Path, candidate: Candidate, capsys: pytest.CaptureFixture[str]
) -> None:
    # The commit still appears exactly once, but no longer as the producer.
    _replace(payload / SBOM, "sky-cua:producer-commit", "sky-cua:other-commit")
    _test_candidate(payload, candidate, capsys)
    _release(payload, candidate)
    _compare(payload, candidate, capsys, error=f"candidate producer mismatch: {SBOM}")


@pytest.mark.parametrize(
    ("damage", "error"),
    [
        ("service", f"candidate payload mismatch: {verify.SERVICE}"),
        ("mode", f"archive mode mismatch: {verify.PACKAGE}/licenses/NOTICE"),
        ("stale sbom", f"non-version change: {SBOM}"),
        (verify.ATTESTATION, f"non-version change: {verify.ATTESTATION}"),
        (PROVENANCE, f"non-version change: {PROVENANCE}"),
        (SBOM, f"non-version change: {SBOM}"),
        ("manifest.json", "non-version change: manifest.json"),
    ],
)
def test_resealed_release_rejects_other_package_changes(
    payload: Path,
    candidate: Candidate,
    capsys: pytest.CaptureFixture[str],
    damage: str,
    error: str,
) -> None:
    _release(payload, candidate)
    if damage == "service":
        path = payload / verify.SERVICE
        path.write_bytes(path.read_bytes() + b"signed again")
    elif damage == "mode":
        path = payload / "licenses/NOTICE"
        path.chmod(path.stat().st_mode ^ 0o100)
    elif damage == "stale sbom":
        _replace(payload / SBOM, verify._revision(TAG), candidate.revision)
    else:
        _edit(payload / damage, builder="other")
    _reseal(payload)
    _compare(payload, candidate, capsys, error=error)


@pytest.mark.parametrize(
    ("damage", "error"),
    [
        ("harness", "release changes more than the standalone version"),
        ("version file mode", "release changes more than the standalone version"),
        ("version file content", f"non-version change: {VERSION_PATH}"),
        ("intermediate commit", "producer_commit mismatch"),
        ("merge", "one candidate parent"),
        ("lightweight tag", "requires the annotated release tag"),
    ],
)
def test_tag_must_be_a_version_only_child_of_the_candidate(
    payload: Path,
    candidate: Candidate,
    capsys: pytest.CaptureFixture[str],
    damage: str,
    error: str,
) -> None:
    parents, extra = [candidate.revision], ""
    if damage in ("harness", "intermediate commit"):
        # The harness is not packaged or inventoried: only Git shows this change.
        _write(verify.REPO_ROOT / HARNESS, "changed harness")
        _git("add", "-f", HARNESS)
    if damage == "intermediate commit":
        parents = [_commit(candidate.revision)]
    elif damage == "merge":
        parents.append(_commit(candidate.revision))
    elif damage == "version file mode":
        # Record modes from the index, whatever the checkout's filesystem supports.
        _git("config", "core.fileMode", "false")
        _git("update-index", "--chmod=+x", str(VERSION_PATH))
    elif damage == "version file content":
        extra = "# unrelated edit\n"
    _release(payload, candidate, *parents, extra=extra)
    if damage == "lightweight tag":
        _git("update-ref", f"refs/tags/{TAG}", verify._revision(TAG))
    _compare(payload, candidate, capsys, error=error)


def _report(**changes: Any) -> dict[str, Any]:
    """The comparable part of an archive report."""
    return {
        "sha256": "a" * 64,
        "components": dict.fromkeys(verify.COMPONENTS, "1"),
        "unclassified_files": [],
        "harness": {"scripts/macos_desktop_smoke.py": "1", "scripts/macos_qa/sequence.py": "1"},
        "sources": {"Cargo.lock": "1", "crates": "1"},
        **changes,
    }


def _required(**changes: Any) -> dict[str, list[str]]:
    result = verify.compare_components(_report(), _report(sha256="b" * 64, **changes))
    required = result["required_suites"]
    assert set(result["reusable_suites"]) == verify.SUITES.keys() - required.keys()
    assert required.keys() >= set(verify.ALWAYS_FRESH)
    return required


def test_unchanged_components_reuse_all_but_the_identity_suites() -> None:
    assert _required().keys() == set(verify.ALWAYS_FRESH)
    # The same archive has the same identity, so an interrupted wave can resume.
    same = verify.compare_components(_report(), _report())
    assert same["required_suites"] == {}
    # Two unknown archives are not the same archive.
    unknown = verify.compare_components(_report(sha256=None), _report(sha256=None))
    assert unknown["required_suites"].keys() == set(verify.ALWAYS_FRESH)


@pytest.mark.parametrize("component", verify.COMPONENTS)
def test_changed_component_reruns_exactly_the_suites_that_use_it(component: str) -> None:
    required = _required(components={**_report()["components"], component: "2"})
    users = {name for name, suite in verify.SUITES.items() if component in suite.components}
    assert required.keys() == users | set(verify.ALWAYS_FRESH)
    assert all(f"changed {component}" in required[name] for name in users)
    # These decide every real effect on the desktop, so they can never miss a reason.
    if component in ("rust_service", "sky_cua_js", "cua_node"):
        assert {"sequence", "checked-effects", "effects", "cua"} <= required.keys()
    if component in ("skills", "browser_client"):
        assert "browse" in required and "sequence" not in required


def test_changed_harness_reruns_its_owner_or_everything() -> None:
    harness = _report()["harness"]
    owned = _required(harness={**harness, "scripts/macos_qa/sequence.py": "2"})
    assert owned.keys() == {"sequence", "fast-actions", *verify.ALWAYS_FRESH}
    for shared in (
        {**harness, "scripts/macos_desktop_smoke.py": "2"},
        {**harness, "scripts/macos_qa/added.py": "1"},
        {"scripts/macos_qa/sequence.py": "1"},
        {},
        None,
    ):
        assert _required(harness=shared).keys() == verify.SUITES.keys()


def test_changed_sources_rerun_the_suites_compiled_from_them() -> None:
    compiled = {name for name, suite in verify.SUITES.items() if suite.source}
    assert {"observation", "appshot-fence", "native-timing"} <= compiled
    for sources in ({"Cargo.lock": "1", "crates": "2"}, {"crates": "1"}, {}, None):
        assert _required(sources=sources).keys() == compiled | set(verify.ALWAYS_FRESH)


@pytest.mark.parametrize(
    "changes",
    [
        {"unclassified_files": ["bin/new-helper"]},
        {"unclassified_files": None},
        {"components": None},
        {"components": {}},
        {"components": dict.fromkeys([*verify.COMPONENTS][1:], "1")},
        {"components": {**dict.fromkeys(verify.COMPONENTS, "1"), "new": "1"}},
    ],
)
def test_anything_unknown_reruns_every_suite(changes: dict[str, Any]) -> None:
    for before, after in ((_report(), _report(**changes)), (_report(**changes), _report())):
        result = verify.compare_components(before, after)
        assert result["reusable_suites"] == []
        assert result["required_suites"].keys() == verify.SUITES.keys()


def test_compare_components_reads_an_earlier_passing_report(
    payload: Path, candidate: Candidate, capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    prior = json.loads(candidate.receipt.read_bytes())
    _release(payload, candidate)
    released = tmp_path / "released.tar.gz"
    standalone._archive_payload(payload, released)
    report = tmp_path / "prior.json"
    args = ["--archive", str(released), "--expected", TAG, "--compare-components", str(report)]

    def run(content: Any) -> tuple[int, dict[str, Any]]:
        _write(report, content)
        capsys.readouterr()
        return verify.main(args), json.loads(capsys.readouterr().out)

    code, result = run(prior)
    assert code == 0
    assert result["component_comparison"]["baseline_sha256"] == sha256_file(candidate.archive)
    assert result["component_comparison"]["required_suites"].keys() == set(verify.ALWAYS_FRESH)

    # A report from before this feature passes, but has nothing to reuse.
    old = {k: v for k, v in prior.items() if k not in ("components", "harness", "sources")}
    code, result = run(old)
    assert code == 0 and result["component_comparison"]["reusable_suites"] == []
    for wrong in (
        [],
        {**prior, "release_eligible": False},
        {**prior, "target": "linux-x64"},
        {**prior, "first_mismatch": "failed"},
    ):
        code, result = run(wrong)
        assert code == 1 and "passing archive report" in result["first_mismatch"]
        assert "component_comparison" not in result

    _write(report, prior)
    args += ["--candidate-archive", str(candidate.archive)]
    args += ["--candidate-receipt", str(candidate.receipt)]
    assert verify.main(args) == 1
    assert "already compares" in json.loads(capsys.readouterr().out)["first_mismatch"]
