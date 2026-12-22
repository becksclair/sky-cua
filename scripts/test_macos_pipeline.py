"""The background pipeline against a real Git remote, with every slow step replaced."""

from __future__ import annotations

import hashlib
import json
import os
import signal
import subprocess
import sys
import threading
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Any

import pytest

import macos_pipeline as pipeline

GIT = ("git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false")


class World:
    """A remote, the pipeline's own checkout and a log of the steps that ran."""

    def __init__(self, folder: Path):
        self.origin, self.writer = folder / "origin.git", folder / "writer"
        self.steps: list[str] = []
        self.waves: list[list[str]] = []
        self.fail: set[str] = set()
        self.exclusion_due = False
        self.release: Callable[[], None] = self.push_release
        self.run("git", "init", "-q", "--bare", "-b", "main", self.origin)
        self.run("git", "clone", "-q", self.origin, self.writer)
        self.commit("first")
        self.git(self.writer, "tag", "-a", "standalone-v0.1.0", "-m", "old")
        self.git(self.writer, "push", "-q", "origin", "standalone-v0.1.0")
        self.git(self.writer, "clone", "-q", str(self.origin), str(pipeline.CHECKOUT))
        (pipeline.CHECKOUT / "dist").mkdir()
        (pipeline.CHECKOUT / ".git/info/exclude").write_text("dist\n")
        (pipeline.CHECKOUT / "dist" / pipeline.ARCHIVE).write_text("archive")
        old = pipeline.RELEASES / "standalone-v0.1.0"
        pipeline.write(old / "result.json", {"state": "passed"})
        (old / pipeline.ARCHIVE).write_text("old")
        pipeline.write(old / "archive.json", self.report("old"))
        pipeline.write(pipeline.CONFIG, {"inputs": {}})

    @staticmethod
    def report(content: str) -> dict[str, Any]:
        digest = hashlib.sha256(content.encode()).hexdigest()
        return {"sha256": digest, "release_eligible": True}

    @staticmethod
    def run(*command: str | Path) -> str:
        return subprocess.check_output(command, text=True).strip()

    def git(self, folder: Path, *args: str) -> str:
        return self.run(*GIT, "-C", str(folder), *args)

    def commit(self, name: str) -> str:
        if name != "first":
            self.git(self.writer, "pull", "-q", "--ff-only", "origin", "main")
        (self.writer / "file").write_text(name)
        self.git(self.writer, "add", "file")
        self.git(self.writer, "commit", "-q", "-m", name)
        self.git(self.writer, "push", "-q", "origin", "main")
        return self.git(self.writer, "rev-parse", "HEAD")

    def make_release(self) -> None:
        self.git(pipeline.CHECKOUT, "commit", "-q", "--allow-empty", "-m", "Release")
        self.git(pipeline.CHECKOUT, "tag", "-a", "standalone-v0.1.1", "-m", "new")

    def push_release(self) -> None:
        self.make_release()
        self.git(pipeline.CHECKOUT, "push", "-q", "origin", "main", "standalone-v0.1.1")

    def step(self, job: pipeline.Job, name: str, command: Sequence[Any], **_: Any) -> Path:
        self.steps.append(name)
        job.result["seconds"][name] = 1.0
        if name == "release":
            self.release()
        if name == "archive":
            due = {"exclusion": ["changed rust_service"]} if self.exclusion_due else {}
            comparison = {"component_comparison": {"required_suites": due}}
            pipeline.write(job.folder / "archive.json", {**self.report("archive"), **comparison})
        if name == "wave":
            command = [str(part) for part in command]
            self.waves.append(command)
            pipeline.write(Path(command[command.index("--output") + 1]) / "wave.json", {})
        if name in self.fail:
            raise pipeline.StepFailed(f"{name} exited 1")
        return job.folder / f"{name}.json"

    def lifecycle(self, job: pipeline.Job) -> None:
        self.steps.append("lifecycle")
        (job.folder / "lifecycle").mkdir(exist_ok=True)

    def work(self) -> list[str]:
        self.steps.clear()
        while pipeline.work_once():
            pass
        return list(self.steps)

    def state(self, folder: Path) -> str:
        return json.loads((folder / "result.json").read_text())["state"]


@pytest.fixture
def world(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> World:
    state = tmp_path / "state"
    real = pipeline.STATE
    for name, value in list(vars(pipeline).items()):
        if isinstance(value, Path) and value.is_relative_to(real):
            monkeypatch.setattr(pipeline, name, state / value.relative_to(real))
    state.mkdir()
    made = World(tmp_path)
    monkeypatch.setattr(pipeline.Job, "step", lambda *args, **kw: made.step(*args, **kw))
    monkeypatch.setattr(pipeline, "report", lambda *_: None)
    monkeypatch.setattr(pipeline, "check_lifecycle", lambda job, *_: made.lifecycle(job))
    monkeypatch.setattr(pipeline, "install_here", lambda *_: made.steps.append("install"))
    monkeypatch.setattr(os, "execv", lambda *_: None)
    return made


def ask(action: str = "release", **details: Any) -> None:
    pipeline.write(pipeline.REQUEST, {"action": action, "at": 1, "version": ["--patch"], **details})


def test_every_new_commit_is_tested_once_and_its_release_reuses_the_wave(world: World) -> None:
    assert world.work() == [], "the released commit needs no candidate"
    commit = world.commit("second")
    assert world.work() == [*pipeline.CHECKS, "build", "archive", "wave"]
    assert world.work() == []

    ask()
    fresh = ["release", "build", "archive", "lifecycle", "wave", "install"]
    assert world.work() == fresh
    assert world.state(pipeline.RELEASES / "standalone-v0.1.1") == "passed"
    wave = world.waves[-1]
    tested = pipeline.CANDIDATES / commit / "wave-01/wave.json"
    assert wave[wave.index("--reuse-from") + 1] == str(tested)
    assert wave[wave.index("--expected") + 1] == "standalone-v0.1.1"
    assert not (pipeline.RELEASES / "standalone-v0.1.1/lifecycle").exists()
    assert world.work() == [], "the release commit itself is no new candidate"


def test_a_failed_candidate_waits_for_a_request_and_continues_from_its_own_wave(
    world: World,
) -> None:
    commit = world.commit("second")
    world.fail = {"wave"}
    world.work()
    assert world.state(pipeline.CANDIDATES / commit) == "failed"
    assert world.work() == []

    ask()
    assert "release" not in world.work(), "a failed candidate was published"
    assert not pipeline.REQUEST.exists()

    world.fail = set()
    ask("retry")
    assert world.work() == [*pipeline.CHECKS, "build", "archive", "wave"]
    wave = world.waves[-1]
    assert wave[wave.index("--reuse-from") + 1].endswith("wave-02/wave.json")
    assert world.state(pipeline.CANDIDATES / commit) == "passed"


def test_the_next_commit_reuses_what_a_failed_wave_passed(world: World) -> None:
    failed = world.commit("second")
    world.fail = {"wave"}
    world.work()
    world.fail = set()
    world.commit("third")
    world.work()
    wave = world.waves[-1]
    earlier = pipeline.CANDIDATES / failed / "wave-01/wave.json"
    assert wave[wave.index("--reuse-from") + 1] == str(earlier)


def test_the_display_is_recorded_when_the_overlay_changed(world: World) -> None:
    world.exclusion_due = True
    world.commit("second")
    world.fail = {"exclusion"}
    ask()
    assert world.work() == [*pipeline.CHECKS, "build", "archive", "wave", "exclusion"]

    world.fail = set()
    ask()
    steps = world.work()
    assert steps.index("exclusion") < steps.index("release")


def test_a_failed_release_can_be_finished_after_main_moved(world: World) -> None:
    world.commit("second")
    world.work()
    ask()
    world.fail = {"wave"}
    world.work()
    world.fail = set()
    world.commit("third")
    assert "install" not in world.work()
    ask("retry")
    assert world.work()[-1] == "install"
    assert world.state(pipeline.RELEASES / "standalone-v0.1.1") == "passed"


def test_status_shows_why_a_release_was_refused(
    world: World, capsys: pytest.CaptureFixture[str]
) -> None:
    pipeline.status()  # Before the first job there is no log.
    world.commit("second")
    world.release = world.make_release
    world.fail = {"release"}
    ask()
    world.work()
    pipeline.LOG.write_text(capsys.readouterr().out)
    pipeline.status()
    assert "release refused" in capsys.readouterr().out.splitlines()[-1]


def test_a_release_that_was_not_pushed_leaves_nothing_behind(world: World) -> None:
    commit = world.commit("second")
    world.release = world.make_release
    world.fail = {"release"}
    ask()
    assert world.work()[-1] == "release"
    assert pipeline.git("rev-parse", "HEAD") == commit
    assert pipeline.git("tag", "--list", "standalone-v0.1.1") == ""

    world.fail, world.release = set(), world.push_release
    ask()
    assert world.work()[-1] == "install"


def test_a_release_continues_when_the_agent_stopped_right_after_the_push(world: World) -> None:
    world.commit("second")

    def push_and_stop() -> None:
        world.push_release()
        raise SystemExit(143)

    world.release = push_and_stop
    ask()
    with pytest.raises(SystemExit):
        world.work()
    world.commit("third")  # Main moves on before the agent starts again.
    steps = world.work()
    assert steps[:2] == ["build", "archive"] and steps.count("install") == 1
    assert "release" not in steps, "one request published twice"
    assert world.state(pipeline.RELEASES / "standalone-v0.1.1") == "passed"


def test_a_release_waits_for_the_remote_when_it_cannot_ask_it(
    world: World, monkeypatch: pytest.MonkeyPatch
) -> None:
    world.commit("second")
    real, offline = pipeline.git, [True]

    def git(*args: str) -> str:
        if args[0] == "ls-remote" and offline[0]:
            raise subprocess.CalledProcessError(128, args)
        return real(*args)

    monkeypatch.setattr(pipeline, "git", git)
    ask()
    for _ in range(2):
        with pytest.raises(subprocess.CalledProcessError):
            world.work()
    offline[0] = False
    world.commit("third")
    assert world.work().count("install") == 1
    assert world.state(pipeline.RELEASES / "standalone-v0.1.1") == "passed"


def test_a_tag_that_another_producer_pushed_first_is_not_ours(world: World) -> None:
    world.commit("second")

    def lose_the_race() -> None:
        world.git(world.writer, "tag", "-a", "standalone-v0.1.1", "-m", "theirs")
        world.git(world.writer, "push", "-q", "origin", "standalone-v0.1.1")
        world.make_release()

    world.release = lose_the_race
    world.fail = {"release"}
    ask()
    world.work()
    assert not (pipeline.RELEASES / "standalone-v0.1.1").exists()


def test_a_release_follows_main_when_it_moves_during_the_candidate(world: World) -> None:
    world.commit("second")

    def main_moved() -> None:
        world.release = world.push_release
        world.commit("third")
        raise pipeline.StepFailed("local HEAD must exactly equal remote main")

    world.release = main_moved
    ask()
    assert world.work()[-1] == "install"
    third = world.git(world.writer, "rev-parse", "HEAD")
    assert world.git(pipeline.CHECKOUT, "rev-parse", "standalone-v0.1.1^") == third


def test_a_release_follows_main_when_its_candidate_fails_meanwhile(world: World) -> None:
    world.commit("second")
    ask()
    pipeline.newest()
    world.fail = {"wave"}
    step = world.step

    def fail_and_move(job: pipeline.Job, name: str, *args: Any, **kwargs: Any) -> Path:
        if name == "wave" and world.fail:
            world.commit("third")
            try:
                return step(job, name, *args, **kwargs)
            finally:
                world.fail = set()
        return step(job, name, *args, **kwargs)

    world.step = fail_and_move  # type: ignore[method-assign]
    assert world.work()[-1] == "install"


def test_a_request_during_a_job_is_kept(world: World) -> None:
    world.commit("second")

    def ask_again() -> None:
        ask("retry")
        world.push_release()

    world.release = ask_again
    ask()
    assert pipeline.work_once()
    assert pipeline.read(pipeline.REQUEST)["action"] == "retry"


def test_the_previous_release_needs_its_verified_archive(world: World) -> None:
    commit = world.commit("second")
    folder = pipeline.RELEASES / "standalone-v0.1.0"
    pipeline.newest()
    assert pipeline.previous_release(commit) == "standalone-v0.1.0"
    (folder / pipeline.ARCHIVE).write_text("changed")
    with pytest.raises(pipeline.StepFailed, match="changed after"):
        pipeline.previous_release(commit)
    (folder / "archive.json").write_text("")
    with pytest.raises(pipeline.StepFailed, match="no verified archive"):
        pipeline.previous_release(commit)

    world.git(world.writer, "tag", "-a", "standalone-v0.2.0", "-m", "made elsewhere")
    world.git(world.writer, "push", "-q", "origin", "standalone-v0.2.0")
    newer = world.commit("third")
    pipeline.newest()
    with pytest.raises(pipeline.StepFailed, match=r"no verified archive of standalone-v0\.2\.0"):
        pipeline.previous_release(newer)


def test_a_stopped_or_failed_release_continues(world: World) -> None:
    world.commit("second")
    world.fail = {"archive"}
    world.work()
    world.fail = set()
    ask("retry")
    world.work()
    ask()
    world.fail = {"wave"}
    world.work()
    folder = pipeline.RELEASES / "standalone-v0.1.1"
    assert world.state(folder) == "failed"
    world.fail = set()
    ask()
    assert world.work()[-1] == "install"

    pipeline.write(folder / "result.json", {"state": "running"})
    world.commit("third")
    steps = world.work()
    assert steps.index("install") < steps.index("wave", steps.index("install"))


def test_stopping_the_agent_lets_the_running_step_clean_up(
    tmp_path: Path,
) -> None:
    ready, cleaned = tmp_path / "ready", tmp_path / "cleaned"
    program = (
        "import signal, sys, time, pathlib\n"
        "def stop(*_):\n    pathlib.Path(sys.argv[2]).touch()\n    sys.exit(1)\n"
        "signal.signal(signal.SIGTERM, stop)\n"
        "pathlib.Path(sys.argv[1]).touch()\ntime.sleep(30)\n"
    )
    job = pipeline.Job(tmp_path / "job", "commit")
    earlier = signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))

    def stop() -> None:
        while not ready.exists():
            threading.Event().wait(0.01)
        os.kill(os.getpid(), signal.SIGTERM)

    threading.Thread(target=stop, daemon=True).start()
    try:
        with pytest.raises(SystemExit):
            command = (sys.executable, "-c", program, ready, cleaned)
            job.step("wave", command, cwd=tmp_path)
    finally:
        signal.signal(signal.SIGTERM, earlier)
    assert cleaned.exists()
    assert json.loads((job.folder / "result.json").read_text())["state"] == "running"


def test_an_installation_replaces_the_running_service(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from macos_qa import packaging

    monkeypatch.setattr(Path, "home", lambda: tmp_path)
    monkeypatch.setattr(pipeline, "wait_until_idle", lambda _: None)
    monkeypatch.setattr(pipeline.Job, "step", lambda *_, **__: None)
    monkeypatch.setattr(pipeline.Job, "verify", lambda *_: None)
    program = tmp_path / ".local/share/sky-cua/service"
    with subprocess.Popen(["sleep", "60"]) as old:

        def executable(pid: int) -> Path:
            assert pid != old.pid, "macOS cannot name a program whose file was deleted"
            return program

        monkeypatch.setattr(packaging, "executable", executable)
        monkeypatch.setattr(
            packaging, "service_pid", lambda _: old.pid if old.poll() is None else 7
        )
        try:
            pipeline.install_here(pipeline.Job(tmp_path / "job", "commit"), tmp_path, "tag")
            assert old.returncode == -signal.SIGTERM
        finally:
            old.kill()


def test_the_service_is_not_replaced_while_an_agent_uses_it(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clock = [0.0]
    readings = iter([1, *range(2, 20), *[20] * 30, *[21] * 36])
    monkeypatch.setattr(pipeline.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(pipeline.time, "sleep", lambda s: clock.__setitem__(0, clock[0] + s))
    monkeypatch.setattr(pipeline, "traffic", lambda _: next(readings))
    pipeline.wait_until_idle(7)
    assert next(readings, None) is None

    busy = iter(range(10_000))
    monkeypatch.setattr(pipeline, "traffic", lambda _: next(busy))
    with pytest.raises(pipeline.StepFailed, match="kept using"):
        pipeline.wait_until_idle(7)
