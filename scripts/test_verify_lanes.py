"""A change runs every lane that may read it, and an unknown change runs all of them."""

import subprocess
from pathlib import Path

import pytest

import verify_lanes as lanes

ALL = {"rust", "python", "js", "kotlin"}
METADATA = {
    "packages": [
        {"name": "sky-cua-platform", "dependencies": [{"name": "serde"}]},
        {"name": "sky-cua-linux", "dependencies": [{"name": "sky-cua-platform"}]},
        {"name": "sky-cua-service", "dependencies": [{"name": "sky-cua-linux"}]},
        {"name": "sky-cua-phone", "dependencies": []},
    ]
}


@pytest.fixture(autouse=True)
def crates(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(lanes.json, "loads", lambda _: METADATA)
    monkeypatch.setattr(lanes.subprocess, "check_output", lambda *_, **__: "")


def commands(*paths: str, system: str = "linux") -> dict[str, str]:
    tasks = lanes.tasks_for(set(paths), system)
    return {task.name.split()[0]: " ".join(task.command) for task in tasks}


@pytest.mark.parametrize(
    ("path", "expected"),
    [
        ("crates/sky-cua-ax/src/lib.rs", {"rust", "python"}),
        ("Cargo.lock", {"rust", "python"}),
        ("scripts/ci_workspace_build.py", {"rust", "python"}),
        ("scripts/live_desktop_smoke.py", {"python"}),
        # A Browser Use test stages the plugin with these.
        ("scripts/build_plugin.py", {"python", "js"}),
        ("scripts/_plugin_bundle.py", {"python", "js"}),
        # It pins the tools that the Gradle and Bun recipes run.
        ("mise.toml", ALL - {"rust"}),
        (".sky-box.toml", {"python"}),
        ("docs/features/phone-use.md", {"python"}),
        ("crates/sky-cua-platform/tests/fixtures/service-protocol-cua-js.json", ALL - {"kotlin"}),
        ("docs/runtime/fixtures/phone-control-v2/hello.json", ALL - {"js"}),
        ("docs/runtime/fixtures/phone-control-v2-content-chunks.json", {"python", "kotlin"}),
        ("resources/overlay/agent_overlay_spec.toml", ALL),
        ("packages/browser-use/fixtures/browse.json", ALL - {"kotlin"}),
        ("runtime/cua-node/src/cli.ts", {"python", "js"}),
        ("android/phone-companion/app/src/main/AndroidManifest.xml", {"kotlin"}),
        ("android/phone-companion/app/build.gradle.kts", {"python", "kotlin"}),
        ("scripts/verify_lanes.py", ALL),
        ("justfile", ALL),
        (".github/workflows/ci.yml", ALL),
        ("opencode.jsonc", set()),
    ],
)
def test_each_path_selects_the_lanes_that_read_it(path: str, expected: set[str]) -> None:
    assert lanes.lanes_for([path]) == expected


def test_unknown_changes_run_everything() -> None:
    assert lanes.lanes_for(None) == ALL
    assert lanes.lanes_for(["docs/a.md", "new-folder/file"]) == ALL
    # A name that only starts like a known file or folder is unknown too.
    assert lanes.lanes_for(["Cargo.toml.orig"]) == lanes.lanes_for(["crates-old/lib.rs"]) == ALL
    for whole in (commands("new-folder/file"), commands("new-folder/file", "crates/x/lib.rs")):
        assert whole == {lane: f"just verify-{lane}" for lane in ALL}


def test_a_crate_runs_its_dependents_and_no_others() -> None:
    command = commands("crates/sky-cua-platform/src/lib.rs")["rust"]
    assert "cargo nextest run -p sky-cua-linux -p sky-cua-platform -p sky-cua-service" in command
    assert "sky-cua-phone" not in command
    assert "sky-cua-linux" not in commands("crates/sky-cua-platform/a.rs", system="darwin")["rust"]
    only_fmt = commands("crates/sky-cua-linux/src/lib.rs", system="windows")["rust"]
    assert "-p sky-cua-service" in only_fmt and "-p sky-cua-linux" not in only_fmt


@pytest.mark.parametrize("also", ["Cargo.lock", "resources/x", "crates/removed-crate/src/lib.rs"])
def test_shared_rust_inputs_run_the_workspace(also: str) -> None:
    assert commands("crates/sky-cua-phone/src/lib.rs", also)["rust"] == "just verify-rust"


def test_only_changed_test_files_narrow_the_python_lane() -> None:
    this = "scripts/test_verify_lanes.py"
    assert commands(this)["python"].endswith(f"--dist worksteal {this}")
    # Other test files import the last one.
    for also in (
        "scripts/build_plugin.py",
        "scripts/test_deleted.py",
        "scripts/test_plugin_bundle.py",
    ):
        assert commands(this, also)["python"] == "just verify-python"


def test_js_packages_run_with_the_tests_that_read_them() -> None:
    sdk, runtime = "packages/sky-cua-js/src/index.ts", "runtime/cua-node/src/cli.ts"
    assert commands(sdk)["js"] == "just verify-js packages/sky-cua-js"
    # The Browser Use tests import the runtime's host.
    assert commands(runtime)["js"] == "just verify-js packages/browser-use runtime/cua-node"
    assert commands("scripts/build_plugin.py")["js"] == "just verify-js packages/browser-use"
    for also in ("packages/browser-use/src/build.ts", "packages/new/index.ts", "resources/x"):
        assert commands(sdk, also)["js"] == "just verify-js"


def test_one_failed_lane_fails_the_run(capsys: pytest.CaptureFixture[str]) -> None:
    passing = lanes.Task("good", ["true"])
    assert lanes.run([passing]) == 0
    assert lanes.run([passing, lanes.Task("bad", ["sh", "-c", "echo reason; exit 3"])]) == 1
    output = capsys.readouterr().out
    assert "FAIL (exit 3)" in output and "\nreason\n" in output


class Repository:
    def __init__(self, root: Path) -> None:
        self.root = root
        root.mkdir()
        self.git("init", "-q", "-b", "main")
        self.commit(**{"old.rs": "a long enough file to be found again\n", "kept": ""})

    def git(self, *args: str) -> str:
        identity = ("-c", "user.name=t", "-c", "user.email=t@example.invalid")
        return lanes.git(*identity, *args, root=self.root).strip()

    def commit(self, **files: str) -> str:
        for name, content in files.items():
            (self.root / name).write_text(content)
        self.git("add", "--all")
        self.git("commit", "-qm", "change")
        return self.git("rev-parse", "HEAD")


@pytest.fixture
def repository(tmp_path: Path) -> Repository:
    return Repository(tmp_path / "main")


def test_a_pull_request_tests_only_what_it_adds_to_a_main_that_moved(
    repository: Repository,
) -> None:
    repository.git("switch", "-qc", "branch")
    (repository.root / "old.rs").rename(repository.root / "new.rs")
    repository.commit()
    repository.git("switch", "-q", "main")
    repository.commit(concurrent="")
    repository.git("merge", "-q", "--no-edit", "branch")
    # A renamed file counts at both of its paths.
    changed = lanes.ci_changes("pull_request", "", repository.root)
    assert changed == {"old.rs", "new.rs"}


def test_a_push_covers_every_commit_since_the_tested_one(
    repository: Repository, tmp_path: Path
) -> None:
    before = repository.git("rev-parse", "HEAD")
    repository.commit(first="")
    repository.commit(second="")
    checkout = tmp_path / "checkout"
    subprocess.run(
        ["git", "clone", "-q", "--depth=1", repository.root.as_uri(), checkout], check=True
    )
    assert lanes.ci_changes("push", before, checkout) == {"first", "second"}


@pytest.mark.parametrize(
    ("event", "before"),
    [("push", ""), ("push", "0" * 40), ("push", "1" * 40), ("workflow_dispatch", "")],
)
def test_a_run_without_a_usable_base_is_unknown(
    repository: Repository, event: str, before: str
) -> None:
    repository.git("remote", "add", "origin", str(repository.root))
    assert lanes.ci_changes(event, before, repository.root) is None


def test_a_pull_request_without_its_merge_parent_is_unknown(repository: Repository) -> None:
    assert lanes.ci_changes("pull_request", "", repository.root) is None


def test_local_changes_cover_every_state_but_not_what_main_gained(repository: Repository) -> None:
    repository.git("switch", "-qc", "branch")
    repository.commit(committed="")
    repository.git("switch", "-q", "main")
    repository.commit(gained="")
    repository.git("switch", "-q", "branch")
    (repository.root / "staged").touch()
    repository.git("add", "staged")
    (repository.root / "kept").write_text("unstaged")
    (repository.root / "untracked é").touch()
    expected = {"committed", "staged", "kept", "untracked é"}
    assert lanes.local_changes("main", repository.root) == expected
    with pytest.raises(subprocess.CalledProcessError):
        lanes.local_changes("no-such-branch", repository.root)


def test_ci_asks_this_table_for_exactly_the_gates_it_has(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(lanes, "ci_changes", lambda *_: {"docs/a.md"})
    monkeypatch.setenv("EVENT", "push")
    assert lanes.main(["ci"]) == 0
    assert capsys.readouterr().out == "rust=false\npython=true\njs=false\n"

    workflow = (lanes.ROOT / ".github/workflows/ci.yml").read_text()
    assert 'python3 scripts/verify_lanes.py ci | tee -a "$GITHUB_OUTPUT"' in workflow
    for lane in lanes.CI_LANES:
        assert f"{lane}: ${{{{ steps.lanes.outputs.{lane} }}}}" in workflow
        assert f"if: needs.changes.outputs.{lane} == 'true'" in workflow
