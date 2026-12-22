"""A pull request may reuse a build only for files that did not change."""

import os
import subprocess
import time
from pathlib import Path

import pytest

import ci_workspace_build as build


def git(root: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(root), *args], check=True)


@pytest.fixture
def checkout(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A checkout whose crate `main` compiled a minute after this checkout was made."""
    monkeypatch.setattr(build, "ROOT", tmp_path)
    for name in ("Cargo.lock", "same.rs", "changed.rs", "removed.rs"):
        (tmp_path / name).write_text(f"{name}\n")
    (tmp_path / "link.rs").symlink_to("same.rs")
    git(tmp_path, "init", "-q")
    git(tmp_path, "add", ".")

    now = time.time()
    (tmp_path / "target").mkdir()
    for name, age in (("dependency", 60), ("crate", -60)):
        output = tmp_path / "target" / name
        output.write_text("built")
        os.utime(output, (now - age, now - age))
    build.save(tmp_path / "build.tar")
    (tmp_path / "target/dependency").unlink()
    (tmp_path / "target/crate").unlink()
    return tmp_path


def test_only_unchanged_files_look_older_than_the_restored_build(checkout: Path) -> None:
    (checkout / "removed.rs").unlink()
    (checkout / "changed.rs").write_text("other")
    (checkout / "added.rs").write_text("added")
    git(checkout, "add", "--all", "*.rs")
    build.restore(checkout / "build.tar")

    assert not (checkout / "target/dependency").exists()  # The dependency cache holds it.
    built = (checkout / "target/crate").stat().st_mtime
    assert built > time.time() + 30
    ages = {path.name: path.stat().st_mtime for path in checkout.glob("*.rs")}
    assert ages.pop("same.rs") == ages.pop("link.rs") == build.LONG_AGO
    assert set(ages) == {"changed.rs", "added.rs"}
    assert min(ages.values()) > built


def test_the_bytes_on_disk_decide_and_not_what_git_stores(checkout: Path) -> None:
    (checkout / ".gitattributes").write_text("same.rs text eol=crlf\n")
    (checkout / "same.rs").unlink()
    git(checkout, "checkout", "--", "same.rs")
    assert (checkout / "same.rs").read_bytes() == b"same.rs\r\n"
    build.restore(checkout / "build.tar")
    assert (checkout / "same.rs").stat().st_mtime > (checkout / "target/crate").stat().st_mtime


def test_nothing_is_reused_when_a_file_becomes_a_link(checkout: Path) -> None:
    (checkout / "changed.rs").unlink()
    (checkout / "changed.rs").symlink_to("same.rs")
    git(checkout, "add", "changed.rs")
    build.restore(checkout / "build.tar")
    assert not (checkout / "target/crate").exists()
    assert (checkout / "same.rs").stat().st_mtime != build.LONG_AGO
