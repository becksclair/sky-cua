"""Plan and run release QA waves against a fake Sky Box. No guest is started."""

from __future__ import annotations

import ast
import contextlib
import json
import os
import re
import shlex
import signal
import struct
import subprocess
import sys
import threading
import time
from collections.abc import Iterator
from functools import partial
from pathlib import Path
from typing import Any

import pytest

import verify_darwin_release as verify
from macos_qa import run_wave
from macos_qa.run_wave import Job, Plan, SkyBox, Wave, WaveError

REVISION = "c" * 40
REPORT: dict[str, Any] = {
    "sha256": "a" * 64,
    "producer_commit": REVISION,
    "release_eligible": True,
    "components": dict.fromkeys(verify.COMPONENTS, "1"),
    "unclassified_files": [],
    "harness": {"scripts/macos_desktop_smoke.py": "1", "scripts/macos_qa/sequence.py": "1"},
    "sources": {"crates": "1"},
}
CONDITIONS = {"guest_image": "image@sha256:1", "host": ["Mac", "27.2"]}
INPUTS = {
    name: {"path": f"/inputs/{name}", "sha256": name}
    for names in (*run_wave.REQUIRED_INPUTS.values(), *run_wave.OPTIONAL_INPUTS.values())
    for name in names
}


STOPS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)


@pytest.fixture(autouse=True)
def _restore_signals() -> Iterator[None]:
    before = [signal.getsignal(stop) for stop in STOPS]
    yield
    for stop, handler in zip(STOPS, before, strict=True):
        signal.signal(stop, handler)


class FakeBox(SkyBox):
    """Writes what a guest would leave behind and records which guests were awake."""

    def __init__(self, folder: Path, *, broken: tuple[str, ...] = (), consent: bool = True):
        super().__init__(queue_wait=0)
        self.folder = folder
        self.broken = broken
        self.flaky: set[str] = set()  # These fail once.
        self.approves = consent
        self.archive = "a" * 64
        self.lock = threading.Lock()
        self.awake: set[Path] = set()
        self.events: list[tuple[str, Any]] = []
        self.active: set[str] = set()
        self.overlaps: list[frozenset[str]] = []
        self.environments: dict[str, dict[str, str]] = {}
        self.arguments: dict[str, list[str]] = {}
        self.meet: threading.Barrier | None = None
        self.foreign = 0
        self.busy = 0.0

    def ran(self) -> list[str]:
        return [suite for kind, job in self.events if kind == "test" for suite in job]

    def test(
        self, tree: Path, job: Job, args: list[str], env: dict[str, str], log: Path
    ) -> dict[str, Any]:
        first = job.suites[0]
        with self.lock:
            self.awake.add(tree)
            self.active.add(first)
            self.overlaps.append(frozenset(self.active))
            self.events.append(("test", job.suites))
            run_id = f"run-{len(self.events)}"
        for suite in job.suites:
            self.environments[suite] = env
            self.arguments[suite] = args
        if self.meet and first not in run_wave.TIMED_SUITES:
            self.meet.wait(timeout=10)
        with self.lock:
            broken = {suite for suite in job.suites if suite in self.broken or suite in self.flaky}
            self.flaky -= broken
        take = self.folder / run_id
        results = {}
        for suite in job.suites:
            evidence = take / "evidence" / (suite if len(job.suites) > 1 else "")
            evidence.mkdir(parents=True, exist_ok=True)
            receipt = {k: REPORT[k] for k in ("producer_commit", "release_eligible")}
            if verify.SUITES[suite].archive and suite != "panel-recovery":
                (evidence / "archive.json").write_text(
                    json.dumps({**receipt, "sha256": self.archive})
                )
            (evidence / "results.json").write_text(run_id)
            status = "FAIL broken" if suite in broken else "PASS"
            results[suite] = {"status": status, "seconds": 1.0}
        if len(job.suites) > 1:
            (take / "evidence/suites.json").write_text(json.dumps(results))
        with self.lock:
            self.active.discard(first)
        return {
            "revision": REVISION,
            "run_id": run_id,
            "state": "failed" if broken else "passed",
            "exit_code": int(bool(broken)),
            "evidence": str(take),
            "seconds": {"guest": 2.0},
        }

    def lease(self, tree: Path) -> str | None:
        return "lease" if tree in self.awake else None

    def release(self, tree: Path) -> None:
        with self.lock:
            if tree in self.awake:
                self.awake.remove(tree)
                self.events.append(("release", tree))

    def consent(self, tree: Path, grant: str, env: dict[str, str]) -> bool:
        self.events.append(("consent", grant))
        self.environments[f"consent {grant}"] = env
        return self.approves

    def changed(self, tree: Path, revision: str, inputs: dict[str, dict[str, str]]) -> list[str]:
        return []

    def guests(self) -> int:
        return len(self.awake) + self.foreign

    def load(self) -> float:
        return self.busy

    def sleep(self, seconds: float) -> None:
        self.events.append(("sleep", seconds))


def _plan(*, benchmark: bool = False, guests: int = 2, **changes: Any) -> Plan:
    rows = run_wave.decide(REPORT, INPUTS, CONDITIONS, benchmark=benchmark, **changes)
    return run_wave.make_plan(rows, INPUTS, guests, benchmark=benchmark)


def _wave(plan: Plan, box: FakeBox, tmp_path: Path, name: str = "wave") -> tuple[int, Any]:
    archive = tmp_path / "archive.tar.gz"
    archive.write_bytes(b"archive")
    report = {**REPORT, "sha256": run_wave.sha256_file(archive)}
    box.archive = report["sha256"]
    output = tmp_path / name
    output.mkdir()
    wave = Wave(
        plan,
        box,
        output,
        archive=archive,
        report=report,
        revision=REVISION,
        inputs=INPUTS,
        conditions=CONDITIONS,
        quiet_wait=40,
    )
    trees = [tmp_path / "one", tmp_path / "two"][: len(plan.lanes)]
    code = wave.run(trees, trees[0] if trees else tmp_path / "one")
    assert not box.awake, "a guest was left running"
    return code, json.loads((output / "wave.json").read_bytes())


def test_every_smoke_suite_has_one_place_in_the_wave() -> None:
    source = (run_wave.ROOT / "scripts/macos_desktop_smoke.py").read_text()
    menus = [
        {item.value for item in node.elts if isinstance(item, ast.Constant)}
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.Tuple)
    ]
    (choices,) = [menu for menu in menus if {"all", "packaging", "sequence"} <= menu]
    assert choices <= {*run_wave.WAVE, *run_wave.NOT_IN_WAVE}
    assert set(run_wave.WAVE) <= choices
    assert len(set(run_wave.WAVE)) == len(run_wave.WAVE)
    assert not set(run_wave.WAVE) & set(run_wave.NOT_IN_WAVE)
    # Exclusion needs a host display recording; operator-soak and upgrade-continuity
    # are opt-in standalone suites.
    assert verify.SUITES.keys() - set(run_wave.WAVE) == {
        "exclusion",
        "operator-soak",
        "upgrade-continuity",
    }
    assert set(run_wave.WAVE) <= verify.SUITES.keys()
    assert {"exclusion", "operator-soak"} <= set(run_wave.NOT_IN_WAVE)
    assert run_wave.SECONDS.keys() <= set(run_wave.WAVE)
    assert set(run_wave.FAST_SECONDS) == set(run_wave.REPEATED)
    for suite in run_wave.REPEATED:
        assert run_wave.FAST_SECONDS[suite] < run_wave.SECONDS[suite]


def test_operator_soak_is_never_scheduled_by_default_or_benchmark_wave() -> None:
    assert "operator-soak" in run_wave.NOT_IN_WAVE
    assert "operator-soak" not in run_wave.WAVE
    for benchmark in (False, True):
        plan = _plan(benchmark=benchmark)
        scheduled = {
            suite for group in (*plan.lanes, plan.timed) for job in group for suite in job.suites
        }
        assert "operator-soak" not in scheduled
        assert "operator-soak" not in plan.suites
        assert "operator-soak" in plan.summary()["not_in_wave"]
    with pytest.raises(SystemExit):
        run_wave.parse(["--dry-run", "--only", "operator-soak"])


def _build_needs() -> dict[str, set[str]]:
    """What build.sh stages for each suite when the archive is set."""
    source = (run_wave.ROOT / "scripts/macos_qa/build.sh").read_text()
    cases = source[source.index("for suite in") : source.index("Unknown macOS QA suite")]
    needs: dict[str, set[str]] = {}
    for names, body in re.findall(r"^        ([a-z][\w| -]*)\)(.*?);;", cases, re.M | re.S):
        found = {word for line in re.findall(r"need ([^;\n]+)", body) for word in line.split()}
        needs.update(dict.fromkeys(names.split(" | "), found))
    return needs


def test_suite_map_matches_what_the_build_stages() -> None:
    needs = _build_needs()
    assert set(run_wave.WAVE) <= needs.keys()
    fixtures = {"Keypad": "Sequence", "ReadingList": "Sequence"}
    for suite in run_wave.WAVE:
        assert verify.SUITES[suite].archive == ("archive" in needs[suite]) or suite == (
            "panel-recovery"  # It takes one file out of the archive itself.
        )
        if needs[suite] & {"tests", '"${daemon[@]}"'}:
            assert verify.SUITES[suite].source, suite
        if suite != "browse":
            engines = set(run_wave.ENGINES) <= set(run_wave.REQUIRED_INPUTS.get(suite, ()))
            assert engines == ("engines" in needs[suite]), suite
        for binary in needs[suite]:
            path = f"scripts/macos_qa/{fixtures.get(binary, binary)}.swift"
            assert suite in verify.HARNESS_OWNERS.get(path, run_wave.WAVE), (suite, path)


def test_suites_that_start_the_node_repl_depend_on_it() -> None:
    qa = run_wave.ROOT / "scripts/macos_qa"
    users = {path.stem for path in qa.glob("*.py") if "installed_repl(" in path.read_text()}
    users.remove("packaging")  # It defines the function. Every installed suite loads it.
    assert {"effects", "indexed", "fence", "cua"} <= users
    smoke = ast.parse((run_wave.ROOT / "scripts/macos_desktop_smoke.py").read_text())
    for branch in ast.walk(smoke):
        if not isinstance(branch, ast.If):
            continue
        loads = {
            (node.module or "").removeprefix("macos_qa.")
            for item in branch.body
            for node in ast.walk(item)
            if isinstance(node, ast.ImportFrom)
        }
        suites = {
            node.value
            for node in ast.walk(branch.test)
            if isinstance(node, ast.Constant)
            and isinstance(node.value, str)
            and node.value in verify.SUITES
        }
        # cua-cancellation shares a branch with the others but talks to the client alone.
        if loads & users:
            for suite in suites - {"cua-cancellation"}:
                assert {"cua_node", "sky_cua_js"} <= set(verify.SUITES[suite].components), suite


@pytest.mark.parametrize("guests", [1, 2])
def test_plan_runs_each_suite_once_and_keeps_the_consent_order(guests: int) -> None:
    plan = _plan(guests=guests)
    assert len(plan.lanes) == guests
    planned = [suite for lane in plan.lanes for job in lane for suite in job.suites]
    alone = run_wave.TIME_LIMITED_SUITES
    assert sorted(planned) == sorted(set(run_wave.WAVE) - set(alone))
    assert [job.suites for job in plan.timed] == [(suite,) for suite in alone]
    benchmark = _plan(guests=guests, benchmark=True)
    assert [job.suites for job in benchmark.timed] == [(s,) for s in run_wave.TIMED_SUITES]

    chain = plan.lanes[-1][: len(run_wave.CONSENT_CHAIN)]
    assert [job.suites for job in chain] == [(suite,) for suite in run_wave.CONSENT_CHAIN]
    jobs = [job.suites for lane in plan.lanes for job in lane if not job.chained]
    # Browse stages another Chrome under the same variable.
    assert ("browse",) in jobs
    # build.sh compiles these for release, and a batch has one number of repetitions.
    assert run_wave.RELEASE_TEST_SUITES in jobs
    for suites in jobs:
        assert set(suites) <= set(run_wave.REPEATED) or not set(suites) & set(run_wave.REPEATED)
    if guests == 2:
        compiled = {s for s in run_wave.WAVE if verify.SUITES[s].source} - set(alone)
        assert compiled <= {suite for job in plan.lanes[0] for suite in job.suites}
        loads = [sum(job.seconds for job in lane) for lane in plan.lanes]
        assert max(loads) < 1.2 * min(loads)


def test_one_lane_needs_no_second_worktree() -> None:
    assert len(_plan(only=("launch", "sequence")).lanes) == 1
    assert len(_plan(only=("dialogs",)).lanes) == 1
    assert _plan(only=("sequence",)).lanes == []


def test_two_guests_overlap_then_time_limits_run_alone(tmp_path: Path) -> None:
    box = FakeBox(tmp_path)
    box.foreign, box.busy = 1, 0.9  # Someone else is using this Mac.
    alone = run_wave.TIME_LIMITED_SUITES
    plan = _plan(only=("packaging", "dialogs", "appshot", *alone))
    assert plan.lanes[0][0].suites == ("appshot", "dialogs")
    box.meet = threading.Barrier(2)  # Breaks unless both guests really run at once.
    code, summary = _wave(plan, box, tmp_path)
    assert code == 3 and summary["state"] == "incomplete"  # --only never proves a whole wave.
    assert max(map(len, box.overlaps)) == 2
    assert all(len(active) == 1 for active in box.overlaps if active & set(alone))
    assert [job for kind, job in box.events if kind == "test"][-3:] == [(s,) for s in alone]
    assert {summary["suites"][suite]["status"] for suite in alone} == {"passed"}
    assert not any(kind == "sleep" for kind, _ in box.events)


def test_a_benchmark_measures_each_timed_suite_on_a_new_guest(tmp_path: Path) -> None:
    box = FakeBox(tmp_path)
    timed_suites = run_wave.TIMED_SUITES
    plan = _plan(only=("packaging", "dialogs", "appshot", *timed_suites), benchmark=True)
    box.meet = threading.Barrier(2)
    code, summary = _wave(plan, box, tmp_path)
    assert code == 3 and summary["state"] == "incomplete"  # --only never proves a whole wave.
    assert max(map(len, box.overlaps)) == 2

    timed = set(timed_suites)
    assert all(len(active) == 1 for active in box.overlaps if active & timed)
    first = next(
        i for i, (kind, job) in enumerate(box.events) if kind == "test" and job[0] in timed
    )
    before, after = box.events[:first], box.events[first:]
    assert sum(kind == "release" for kind, _ in before) == 2
    # Each measurement gets a new guest and is over before the next one starts.
    order = [(kind, job) for kind, job in after if kind in ("test", "release")]
    assert [kind for kind, _ in order] == ["test", "release"] * len(timed)
    assert [job[0] for kind, job in order if kind == "test"] == [*timed_suites]
    assert all(box.environments[suite]["SKY_BOX_MAX_GUESTS"] == "1" for suite in timed)


def test_full_wave_passes_and_records_every_result(tmp_path: Path) -> None:
    box = FakeBox(tmp_path)
    code, summary = _wave(_plan(), box, tmp_path)
    assert code == 0 and summary["state"] == "passed"
    assert summary["schema_version"] == 1 and summary["errors"] == []
    assert summary.keys() == {
        "schema_version",
        "benchmark",
        "state",
        "started_at",
        "finished_at",
        "revision",
        "archive",
        "conditions",
        "plan",
        "suites",
        "retried",
        "errors",
    }
    assert summary["retried"] == {}
    assert sorted(box.ran()) == sorted(run_wave.WAVE)
    for suite, row in summary["suites"].items():
        assert row["status"] == "passed", suite
        assert row["archive_sha256"] == summary["archive"]["sha256"]
        assert row["evidence_sha256"] == run_wave.tree_digest(Path(row["evidence"]))
        assert row["run_id"] and row["seconds"] and Path(row["log"]).parent == tmp_path / "wave"
    # Two approvals, in order, after the checks that need an app without them.
    events = [(k, v) for k, v in box.events if k == "consent" or v == ("cua-denied",)]
    assert events == [
        ("test", ("cua-denied",)),
        ("consent", "screen-recording"),
        ("consent", "accessibility"),
    ]
    # A parked guest is woken for the suite that needs the approval, not for every suite.
    assert box.environments["consent screen-recording"]["MACOS_QA_SUITE"] == "cua-screen-only"
    assert box.environments["consent accessibility"]["MACOS_QA_SUITE"] == "upgrade"


def test_suites_after_the_consent_chain_get_a_new_guest(tmp_path: Path) -> None:
    box = FakeBox(tmp_path)
    _wave(_plan(guests=1), box, tmp_path)
    kinds = [kind for kind, _ in box.events if kind != "sleep"]
    last = box.events.index(("test", ("launch",)))
    assert "release" not in kinds[:last]
    assert box.events[last + 1][0] == "release" and box.events[last + 2][0] == "test"


def test_default_and_benchmark_waves_run_every_suite_and_differ_only_in_repetitions(
    tmp_path: Path,
) -> None:
    assert run_wave.REPEATED == ("sequence", "checked-effects", "appshot-fence")
    for benchmark, repetitions, name in ((False, "5", "default"), (True, "100", "benchmark")):
        box = FakeBox(tmp_path)
        code, summary = _wave(_plan(benchmark=benchmark), box, tmp_path, name)
        assert code == 0 and summary["benchmark"] is benchmark
        for suite in ("sequence", "checked-effects", "appshot-fence"):
            assert box.arguments[suite] == ["--repetitions", repetitions]
            assert summary["suites"][suite]["repetitions"] == int(repetitions)
        assert box.arguments["effects"] == []
        # Both default and benchmark run every suite in WAVE, with zero deferred suites.
        assert set(box.ran()) == set(run_wave.WAVE)
        assert {"native-timing", "preview-regions"} <= set(box.ran())
        assert "deferred" not in summary["plan"]


def test_a_failure_stops_nothing_else(tmp_path: Path) -> None:
    box = FakeBox(tmp_path, broken=("presence",))
    code, summary = _wave(_plan(), box, tmp_path)
    assert code == 1 and summary["state"] == "failed"
    rows = summary["suites"]
    assert rows["presence"]["status"] == "failed"
    assert {row["status"] for suite, row in rows.items() if suite != "presence"} == {"passed"}
    assert box.ran().count("presence") == 2 and len(box.ran()) == len(run_wave.WAVE) + 1


def test_a_failed_suite_gets_one_more_try_and_keeps_its_first_result(tmp_path: Path) -> None:
    box = FakeBox(tmp_path)
    box.flaky = {"dialogs", "cua", "sequence"}
    code, summary = _wave(_plan(), box, tmp_path)
    assert code == 0 and summary["state"] == "passed"
    # An approval needs the app that upgrade-denied installs in the same guest.
    again = {"dialogs", "upgrade-denied", "cua", "launch", "sequence"}
    assert summary["retried"].keys() == again
    ran = box.ran()
    assert {suite for suite in ran if ran.count(suite) == 2} == again - {"launch"}
    assert ran[-1] == "sequence" and ran.index("cua") < ran.index("launch")
    for suite in ("dialogs", "cua", "sequence"):
        first, row = summary["retried"][suite], summary["suites"][suite]
        assert first["status"] == "failed" and first["evidence"] != row["evidence"]
        assert Path(first["evidence"]).is_dir() and first["log"] != row["log"]
        assert row["reasons"] == ["passed on the second try"]
    assert summary["suites"]["upgrade-denied"]["reasons"] == ["ran"]


def test_broken_chain_stops_on_that_guest_only(tmp_path: Path) -> None:
    box = FakeBox(tmp_path, broken=("upgrade-denied",))
    code, summary = _wave(_plan(), box, tmp_path)
    rows = summary["suites"]
    assert code == 1
    assert rows["packaging"]["status"] == "passed"
    after = run_wave.CONSENT_CHAIN[2:]
    assert {rows[suite]["status"] for suite in after} == {"blocked"}
    assert not set(after) & set(box.ran())
    assert rows["indexed"]["status"] == "passed"


def test_missing_approval_leaves_the_wave_incomplete(tmp_path: Path) -> None:
    box = FakeBox(tmp_path, consent=False)
    code, summary = _wave(_plan(), box, tmp_path)
    assert code == 3 and summary["state"] == "incomplete"
    waiting = {s for s, row in summary["suites"].items() if row["status"] == "needs-consent"}
    assert waiting == run_wave.GRANTS.keys()
    assert not waiting & set(box.ran())
    assert summary["suites"]["sequence"]["status"] == "passed"


@pytest.mark.parametrize(
    ("damage", "reason"),
    [
        ({"sha256": "0" * 64}, "archive receipt mismatch: sha256"),
        (None, "no archive receipt"),
    ],
)
def test_a_pass_needs_a_receipt_for_this_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, damage: Any, reason: str
) -> None:
    box = FakeBox(tmp_path)
    original = box.test

    def test(*args: Any) -> dict[str, Any]:
        report = original(*args)
        path = Path(report["evidence"]) / "evidence/archive.json"
        if damage:
            path.write_text(json.dumps({**json.loads(path.read_bytes()), **damage}))
        else:
            path.unlink()
        return report

    monkeypatch.setattr(box, "test", test)
    code, summary = _wave(_plan(only=("gestures",)), box, tmp_path)
    assert code == 1
    assert reason in summary["suites"]["gestures"]["reasons"][0]


@pytest.mark.parametrize(
    ("change", "reason"),
    [
        ({"revision": "d" * 40}, "changed its commit"),
        ({"state": "failed", "exit_code": 3}, "exited 3 with no failing suite"),
        ({"evidence": "/nowhere"}, "left no result"),
    ],
)
def test_a_batch_is_never_trusted_beyond_its_evidence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, change: dict[str, Any], reason: str
) -> None:
    box = FakeBox(tmp_path)
    original = box.test
    monkeypatch.setattr(box, "test", lambda *args: {**original(*args), **change})
    code, summary = _wave(_plan(only=("dialogs", "appshot")), box, tmp_path)
    assert code == 1
    for suite in ("dialogs", "appshot"):
        assert summary["suites"][suite]["status"] == "failed"
        assert reason in summary["suites"][suite]["reasons"][0]


def test_sky_box_failure_or_stuck_guest_blocks_measurements(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def refuse(*_args: Any) -> Any:
        raise WaveError("Sky Box exited 1 without a result")

    box = FakeBox(tmp_path)
    monkeypatch.setattr(box, "test", refuse)
    plan = _plan(only=("dialogs", "sequence"))
    code, summary = _wave(plan, box, tmp_path, "refused")
    assert code == 1 and summary["state"] == "failed"
    for suite in ("dialogs", "sequence"):
        assert summary["suites"][suite]["status"] == "failed"

    for name, only, ran, error in (
        ("stuck", ("dialogs", "sequence"), ["dialogs"], "lane 1"),
        ("stuck-timed", ("sequence", "effects"), ["sequence"], "Sky Box"),
    ):
        box = FakeBox(tmp_path)
        monkeypatch.setattr(box, "release", refuse)
        with pytest.raises(AssertionError, match="left running"):
            _wave(_plan(only=only, benchmark="timed" in name), box, tmp_path, name)
        summary = json.loads((tmp_path / name / "wave.json").read_bytes())
        assert summary["state"] == "failed" and error in summary["errors"][0]
        assert box.ran() == ran


def test_measurements_need_a_quiet_host(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    plan = partial(_plan, only=("sequence", "effects"), benchmark=True)
    for name, attribute, value in (("guest", "foreign", 1), ("load", "busy", 0.9)):
        box = FakeBox(tmp_path)
        setattr(box, attribute, value)
        code, summary = _wave(plan(), box, tmp_path, name)
        assert code == 3 and box.ran() == []
        for suite in ("sequence", "effects"):
            assert "never became quiet" in summary["suites"][suite]["reasons"][0]
        # One wait decides for every remaining measurement.
        assert box.events.count(("sleep", run_wave.QUIET_INTERVAL)) == 40 / run_wave.QUIET_INTERVAL

    box = FakeBox(tmp_path)
    monkeypatch.setattr(box, "guests", lambda: json.loads("not JSON"))
    code, summary = _wave(plan(), box, tmp_path, "unreadable")
    assert code == 3 and box.ran() == []
    assert "cannot tell" in summary["suites"]["sequence"]["reasons"][0]


@pytest.mark.parametrize("view", ["brief", "unreadable", "interrupt", "unreadable interrupt"])
def test_a_disturbed_measurement_is_never_recorded_as_passed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, view: str
) -> None:
    """The guest passes every time. Only what the host saw meanwhile differs."""
    box = FakeBox(tmp_path)
    seen, started = threading.Event(), threading.Event()
    original = box.test

    def test(*args: Any) -> dict[str, Any]:
        if args[1].suites != ("sequence",):
            return original(*args)
        started.set()
        assert (box.stopped if "interrupt" in view else seen).wait(10)
        return original(*args)

    def guests() -> int:
        if not started.is_set() or seen.is_set():
            if view == "unreadable interrupt" and started.is_set():
                raise KeyboardInterrupt
            return len(box.awake)
        seen.set()
        if view.startswith("unreadable"):
            raise json.JSONDecodeError("not JSON", "", 0)
        if view == "interrupt":
            raise KeyboardInterrupt
        return 2  # It starts and leaves again while the suite runs.

    real_wait = run_wave.wait
    monkeypatch.setattr(box, "test", test)
    monkeypatch.setattr(box, "guests", guests)
    monkeypatch.setattr(run_wave, "wait", lambda runs, **_: real_wait(runs, timeout=0.05))
    code, summary = _wave(_plan(only=("sequence", "effects"), benchmark=True), box, tmp_path)
    assert box.ran()[0] == "sequence"  # It ended because the runner looked, not on a timeout.
    row = summary["suites"]["sequence"]
    if "interrupt" in view:
        assert code == 1 and summary["state"] == "failed"
        assert summary["errors"] == ["interrupted"] and row["status"] == "planned"
        assert summary["suites"]["effects"]["status"] == "planned"
    else:
        reason = "ran beside" if view == "brief" else "not JSON"
        first = summary["retried"]["sequence"]
        assert first["status"] == "failed" and reason in first["reasons"][0]
        assert row["status"] == "passed" and box.ran() == ["sequence", "effects", "sequence"]
        # The next measurement starts on a new guest, so it stands on its own.
        assert summary["suites"]["effects"]["status"] == "passed"


def test_interrupt_releases_the_guests_and_starts_nothing_else(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    box = FakeBox(tmp_path)
    entered = threading.Event()
    original = box.test

    def test(*args: Any) -> dict[str, Any]:
        entered.set()
        assert box.stopped.wait(10)
        return original(*args)

    def wait(*_args: Any, **_kwargs: Any) -> None:
        assert entered.wait(10)
        raise KeyboardInterrupt

    monkeypatch.setattr(box, "test", test)
    monkeypatch.setattr(run_wave, "wait", wait)
    code, summary = _wave(_plan(guests=1), box, tmp_path)
    assert code == 1 and summary["errors"] == ["interrupted"]
    assert box.ran() == ["packaging"]


@pytest.mark.parametrize("stuck", [False, True])
def test_stop_during_a_release_still_releases_every_guest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, stuck: bool
) -> None:
    box = FakeBox(tmp_path)
    release = box.release
    calls = []

    def cut_short(tree: Path) -> None:
        calls.append(tree)
        if len(calls) == 1:
            raise KeyboardInterrupt
        release(tree)
        if stuck:
            raise WaveError("cannot release the guest")

    monkeypatch.setattr(box, "release", cut_short)
    code, summary = _wave(_plan(only=("sequence", "effects"), benchmark=True), box, tmp_path)
    assert code == 1 and box.ran() == ["sequence"] and len(calls) == 2
    assert summary["errors"] == ["interrupted", *["cannot release the guest"] * stuck]
    # A second request cannot cut the cleanup short.
    signal.raise_signal(signal.SIGINT)
    assert signal.getsignal(signal.SIGINT) is not signal.SIG_IGN


def test_record_is_finished_without_a_terminal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def closed(*_args: Any, **_kwargs: Any) -> None:
        raise BrokenPipeError

    monkeypatch.setattr("builtins.print", closed)
    code, summary = _wave(_plan(), FakeBox(tmp_path), tmp_path)
    assert code == 0 and summary["state"] == "passed"


def _baseline(tmp_path: Path, *, benchmark: bool = True, **changes: Any) -> dict[str, Any]:
    """An earlier passing wave (default 100-rep benchmark baseline)."""
    evidence = tmp_path / "earlier"
    evidence.mkdir(exist_ok=True)
    (evidence / "results.json").write_text("passed")
    rows = run_wave.decide(REPORT, INPUTS, CONDITIONS, benchmark=benchmark)
    for suite, row in rows.items():
        row.update(
            status="passed",
            archive_sha256="b" * 64,
            evidence=str(evidence),
            evidence_sha256=run_wave.tree_digest(evidence),
            run_id=f"earlier-{suite}",
        )
    return {
        "path": "/earlier/wave.json",
        "archive": {**REPORT, "sha256": "b" * 64},
        "conditions": CONDITIONS,
        "suites": rows,
        **changes,
    }


def _fresh(
    baseline: dict[str, Any],
    *,
    benchmark: bool = True,
    inputs: dict[str, Any] = INPUTS,
    conditions: dict[str, Any] = CONDITIONS,
    **report: Any,
) -> set[str]:
    rows = run_wave.decide({**REPORT, **report}, inputs, conditions, baseline, benchmark=benchmark)
    fresh = {suite for suite, row in rows.items() if row["status"] == "planned"}
    assert all(row["reasons"] for row in rows.values())
    assert {row["status"] for row in rows.values()} <= {"planned", "reused"}
    return fresh


def test_unchanged_release_reuses_the_earlier_evidence(tmp_path: Path) -> None:
    baseline = _baseline(tmp_path, benchmark=True)
    always = set(verify.ALWAYS_FRESH)
    for benchmark in (False, True):  # One hundred repetitions also cover five.
        assert _fresh(baseline, benchmark=benchmark) == always
    # Legacy wave.json files carrying "mode": "full"/"fast" still reuse cleanly by repetitions.
    legacy_full = {**baseline, "schema_version": 1, "mode": "full"}
    legacy_path = tmp_path / "legacy-full.json"
    legacy_path.write_text(json.dumps(legacy_full))
    loaded = run_wave.load_baseline(legacy_path)
    assert _fresh(loaded, benchmark=False) == always
    assert _fresh(loaded, benchmark=True) == always

    rows = run_wave.decide(REPORT, INPUTS, CONDITIONS, baseline, benchmark=True)
    row = rows["sequence"]
    assert row["status"] == "reused" and row["run_id"] == "earlier-sequence"
    assert row["archive_sha256"] == "b" * 64 and row["reused_from"] == "/earlier/wave.json"

    code, summary = _wave(
        run_wave.make_plan(rows, INPUTS, 2, benchmark=True), FakeBox(tmp_path), tmp_path
    )
    assert code == 0 and summary["state"] == "passed"
    assert summary["suites"]["sequence"]["run_id"] == "earlier-sequence"


def test_reuse_fails_closed(tmp_path: Path) -> None:
    always = set(verify.ALWAYS_FRESH)
    everything = set(run_wave.WAVE)
    timed = set(run_wave.TIMED_SUITES)
    baseline = _baseline(tmp_path)

    changed = {**REPORT["components"], "skills": "2"}
    assert _fresh(baseline, components=changed) == always | {"browse"}
    service = _fresh(baseline, components={**REPORT["components"], "rust_service": "2"})
    assert service == everything - {"panel-recovery"}
    assert _fresh(baseline, unclassified_files=["new"]) == everything
    assert _fresh(baseline, harness={**REPORT["harness"], "scripts/new.py": "1"}) == everything
    owned = {**REPORT["harness"], "scripts/macos_qa/sequence.py": "2"}
    assert _fresh(baseline, harness=owned) == always | {"sequence", "fast-actions"}

    for image in ("image@sha256:2", None):
        conditions = {**CONDITIONS, "guest_image": image}
        assert _fresh(baseline, conditions=conditions) == everything
        assert _fresh({**baseline, "conditions": conditions}, conditions=conditions) == (
            always if image else everything
        )
    other_host = {**CONDITIONS, "host": ["Mac", "28.0"]}
    assert _fresh(baseline, conditions=other_host) == always | timed

    other_brave = {**INPUTS, "MACOS_QA_CHROMIUM_APP": {"path": "/new", "sha256": "new"}}
    users = {s for s, names in run_wave.REQUIRED_INPUTS.items() if "MACOS_QA_CHROMIUM_APP" in names}
    assert _fresh(baseline, inputs=other_brave) == always | users

    for status in ("failed", "blocked", "needs-consent", "deferred", "planned"):
        earlier = _baseline(tmp_path)
        earlier["suites"]["dialogs"]["status"] = status
        assert _fresh(earlier) == always | {"dialogs"}
    earlier = _baseline(tmp_path)
    earlier["suites"]["sequence"]["repetitions"] = 5
    earlier["suites"]["appshot-fence"]["repetitions"] = 5
    assert _fresh(earlier, benchmark=True) == always | {"sequence", "appshot-fence"}
    assert _fresh(earlier, benchmark=False) == always
    default = _baseline(tmp_path, benchmark=False)
    assert _fresh(default, benchmark=False) == always
    assert _fresh(default, benchmark=True) == always | timed
    del earlier["suites"]["menu"]
    assert _fresh(earlier, benchmark=False) == always | {"menu"}

    (tmp_path / "earlier/results.json").write_text("edited")
    assert _fresh(baseline) == everything
    (tmp_path / "earlier/results.json").unlink()
    (tmp_path / "earlier").rmdir()
    assert _fresh(baseline) == everything


def test_failed_wave_resumes_on_the_same_archive(tmp_path: Path) -> None:
    box = FakeBox(tmp_path, broken=("presence", "cua"))
    code, _ = _wave(_plan(), box, tmp_path, "first")
    assert code == 1
    baseline = run_wave.load_baseline(tmp_path / "first/wave.json")
    rows = run_wave.decide(baseline["archive"], INPUTS, CONDITIONS, baseline, benchmark=False)
    fresh = {suite for suite, row in rows.items() if row["status"] == "planned"}
    # An approval needs the app that upgrade-denied installs in the same guest.
    assert fresh == {"presence", "cua", "launch", "upgrade-denied"}
    assert "installs the app for cua, launch" in rows["upgrade-denied"]["reasons"]

    plan = run_wave.make_plan(rows, INPUTS, 2, benchmark=False)
    box = FakeBox(tmp_path / "again")
    code, summary = _wave(plan, box, tmp_path, "second")
    assert code == 0 and summary["state"] == "passed"
    assert set(box.ran()) == fresh


def test_result_is_rejected_if_its_inputs_changed_during_the_run(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    box = FakeBox(tmp_path)
    checked = []

    def changed(_tree: Path, revision: str, inputs: dict[str, Any]) -> list[str]:
        assert revision == REVISION
        checked.append(set(inputs))
        return ["/inputs/brave"]

    monkeypatch.setattr(box, "changed", changed)
    code, summary = _wave(_plan(only=("gestures",)), box, tmp_path)
    assert code == 1 and checked == [set(run_wave.ENGINES)] * 2
    assert "changed during the run" in summary["suites"]["gestures"]["reasons"][0]


def test_wave_runs_its_own_copy_of_the_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    archive = tmp_path / "archive.tar.gz"
    archive.write_bytes(b"archive")
    box = FakeBox(tmp_path)
    box.archive = run_wave.sha256_file(archive)
    report = {**REPORT, "sha256": box.archive}
    monkeypatch.setattr(run_wave, "verify_archive", lambda *_: report)
    monkeypatch.setattr(run_wave, "gather_inputs", lambda _: {})
    monkeypatch.setattr(run_wave, "check_trees", lambda *_: [])
    monkeypatch.setattr(run_wave, "git", lambda *_: REVISION)
    monkeypatch.setattr(run_wave, "catch_signals", lambda: None)
    args = ["--archive", str(archive), "--only", "menu", "--json", "--output"]
    assert run_wave.main([*args, str(tmp_path / "first")], box) == 3
    assert json.loads(capsys.readouterr().out)["suites"]["menu"]["status"] == "passed"
    used = Path(box.environments["menu"]["MACOS_QA_ARCHIVE"])
    assert used == tmp_path / "first/archive.tar.gz" and used.read_bytes() == b"archive"

    archive.write_bytes(b"rebuilt")
    assert run_wave.main([*args, str(tmp_path / "second")], box) == 2
    assert "changed after its verification" in capsys.readouterr().err
    assert run_wave.main([*args, str(run_wave.ROOT / "evidence")], box) == 2
    assert box.ran() == ["menu"]


def test_job_environment_stages_only_declared_inputs(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("MACOS_QA_BRAVE_APP", "/stray")
    monkeypatch.setenv("MACOS_QA_CHROMIUM_APP", "/stray")

    def environment(*suites: str) -> dict[str, str]:
        job = Job(suites, 0)
        env = run_wave.job_environment(job, Path("/archive"), INPUTS, solo=False)
        assert env["MACOS_QA_SUITE"] == " ".join(suites) and "SKY_BOX_MAX_GUESTS" not in env
        return {k: v for k, v in env.items() if k.startswith("MACOS_QA_") and "SUITE" not in k}

    assert environment("menu", "dialogs") == {"MACOS_QA_ARCHIVE": "/archive"}
    assert environment("gestures").keys() == {"MACOS_QA_ARCHIVE", *run_wave.ENGINES}
    browse = environment("browse")
    assert browse["MACOS_QA_CHROMIUM_APP"] == f"/inputs/{run_wave.BROWSE_CHROMIUM}"
    assert run_wave.BROWSE_CHROMIUM not in browse


def test_dry_run_prints_the_plan_without_a_guest(
    capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    box = FakeBox(tmp_path)
    monkeypatch.setattr(run_wave, "gather_inputs", lambda _: {})
    assert run_wave.main(["--dry-run", "--json"], box) == 0
    result = json.loads(capsys.readouterr().out)
    plan = result["plan"]
    assert result["state"] == "planned" and result["archive"] is None
    assert plan["benchmark"] is False
    assert len(plan["functional_lanes"]) == 2
    assert plan["alone"] == list(run_wave.TIME_LIMITED_SUITES)
    assert "deferred" not in plan
    assert plan["reused"] == [] and len(plan["fresh"]) == len(run_wave.WAVE)
    assert result["suites"]["sequence"]["repetitions"] == 5
    assert result["suites"]["checked-effects"]["repetitions"] == 5
    assert result["suites"]["appshot-fence"]["repetitions"] == 5
    default_seconds = plan["estimated_guest_seconds"]
    assert default_seconds > 0
    assert plan["not_in_wave"] == list(run_wave.NOT_IN_WAVE)
    # Missing inputs show up here rather than halfway through a wave.
    assert any("MACOS_QA_FENCE_BASE is missing for appshot-fence" in p for p in plan["problems"])

    assert run_wave.main(["--dry-run", "--json", "--benchmark"], box) == 0
    bench = json.loads(capsys.readouterr().out)
    assert bench["plan"]["benchmark"] is True
    assert bench["suites"]["sequence"]["repetitions"] == 100
    assert bench["suites"]["checked-effects"]["repetitions"] == 100
    assert bench["suites"]["appshot-fence"]["repetitions"] == 100
    assert bench["plan"]["estimated_guest_seconds"] > default_seconds

    assert run_wave.main(["--dry-run"], box) == 0
    text = capsys.readouterr().out
    assert "wave: default," in text and "then alone: sequence" in text and "problem: " in text
    assert "not in the wave: all, " in text and "operator-soak" in text
    assert box.events == []


def test_real_run_refuses_what_it_cannot_trust(
    capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    box = FakeBox(tmp_path)
    with pytest.raises(SystemExit):
        run_wave.main([], box)
    with pytest.raises(SystemExit):
        run_wave.main(["--dry-run", "--mode", "fast"], box)
    for count in ("0", "3"):
        with pytest.raises(SystemExit):
            run_wave.main(["--dry-run", "--max-functional-guests", count], box)

    archive = tmp_path / "archive.tar.gz"
    archive.write_bytes(b"not an archive")
    assert run_wave.main(["--archive", str(archive)], box) == 2
    assert "archive verification failed" in capsys.readouterr().err

    head = run_wave.git(run_wave.ROOT, "rev-parse", "HEAD")
    monkeypatch.setattr(run_wave, "verify_archive", lambda *_: REPORT)
    monkeypatch.setattr(run_wave, "gather_inputs", lambda _: {})
    box.awake.add(run_wave.ROOT)
    assert run_wave.main(["--archive", str(archive), "--lane", str(run_wave.ROOT)], box) == 2
    output = capsys.readouterr().out
    assert "already has a guest" in output and "must name another worktree" in output
    assert "MACOS_QA_FENCE_BASE is missing" in output
    assert run_wave.check_trees([run_wave.ROOT], "0" * 40, box)[0].endswith(f"not at {'0' * 40}")
    assert not any("not at" in p for p in run_wave.check_trees([run_wave.ROOT], head, box))

    for content in (
        [],
        {"schema_version": 2},
        {"schema_version": 1},
        {"schema_version": 1, "archive": {}, "conditions": {}, "suites": {}},
    ):
        wave = tmp_path / "wave.json"
        wave.write_text(json.dumps(content))
        assert run_wave.main(["--dry-run", "--reuse-from", str(wave)], box) == 2
    assert box.events == []


def test_sky_box_client_reads_the_documented_contract(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    program = tmp_path / "sky-box"
    monkeypatch.setattr(run_wave, "SKY_BOX", program)

    def answer(script: str) -> None:
        program.write_text(f"#!/bin/sh\n{script}\n")
        program.chmod(0o755)

    box = SkyBox(queue_wait=7)
    log = tmp_path / "log"
    job = Job(("menu", "dialogs"), 0)
    answer("""echo "$@" > args; echo guest output >&2; echo noise; echo '{"state": "passed"}'""")
    report = box.test(tmp_path, job, ["--repetitions", "5"], {"PATH": "/usr/bin:/bin"}, log)
    assert report == {"state": "passed"}
    sent = (tmp_path / "args").read_text().strip()
    assert sent == "--wait 7 test -- menu dialogs --repetitions 5"
    assert "guest output" in log.read_text()
    # A failing suite still reports. A Sky Box failure prints no result.
    answer("""echo '{"state": "failed", "exit_code": 1}'; exit 1""")
    assert box.test(tmp_path, job, [], {}, log)["exit_code"] == 1
    # Sky Box parks a finished guest for a waiting worktree, and is busy meanwhile.
    naps: list[float] = []
    monkeypatch.setattr(box, "sleep", naps.append)
    busy = "echo 'sky-box: Another guest command is using this worktree' >&2; exit 1"
    answer(f"""[ -e busy ] || {{ touch busy; {busy}; }}; echo '{{"state": "passed"}}'""")
    assert box.test(tmp_path, job, [], {"PATH": "/usr/bin:/bin"}, log) == {"state": "passed"}
    assert naps == [2]
    answer("echo 'sky-box: no such image' >&2; exit 1")
    with pytest.raises(WaveError, match="exited 1 without a result"):
        box.test(tmp_path, job, [], {}, log)

    with pytest.raises(WaveError, match="cannot read the guest lease"):
        box.lease(tmp_path)
    answer("echo 'sky-box: This worktree has no leased guest' >&2; exit 1")
    assert box.lease(tmp_path) is None
    box.release(tmp_path)
    answer('ps -o pgid= -p $$ > group; echo \'{"lease_id": "1"}\'')
    assert box.lease(tmp_path) == "1"
    assert int((tmp_path / "group").read_text()) != os.getpgrp()  # Ctrl-C cannot reach it.
    answer("""[ "$1" = status ] || exit 1; echo '{"lease_id": "1"}'""")
    assert box.lease(tmp_path) == "1"
    with pytest.raises(WaveError, match="cannot release"):
        box.release(tmp_path)

    # An interrupted run holds its locks until its guest operation has ended.
    naps.clear()
    answer(
        """echo "$@" >> calls
        case $(wc -l < calls) in
            *1) echo 'sky-box: Another guest command is using this worktree' >&2; exit 1 ;;
            *3) echo 'sky-box: Finish the active guest operation first' >&2; exit 1 ;;
        esac
        echo '{"lease_id": "1"}'"""
    )
    box.release(tmp_path)
    calls = (tmp_path / "calls").read_text().splitlines()
    assert calls == ["status", "status", *["release --lease 1"] * 2] and len(naps) == 2
    answer(busy)
    with pytest.raises(WaveError, match="still busy"):
        box.release(tmp_path)

    assert not box.consent(tmp_path, "accessibility", {})
    approver = SkyBox(0, "/bin/test accessibility =")
    assert approver.consent(tmp_path, "accessibility", {})
    assert not approver.consent(tmp_path, "screen-recording", {})


def _stubborn_sky_box() -> str:
    """A mock that records SIGINT, ignores SIGTERM, and exits after 30s if orphaned."""
    return (
        f"#!{sys.executable}\n"
        "import os, signal, time\n"
        "from pathlib import Path\n"
        "signal.signal(signal.SIGINT, lambda *_: Path('stopped').touch())\n"
        "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
        "Path('group').write_text(str(os.getpid()))\n"
        "Path('started').touch()\n"
        "deadline = time.monotonic() + 30\n"
        "while time.monotonic() < deadline:\n"
        "    time.sleep(0.1)\n"
    )


def _wait_for(path: Path, timeout: float = 10) -> None:
    deadline = time.monotonic() + timeout
    while not path.exists():
        assert time.monotonic() < deadline, f"timed out waiting for {path.name}"
        time.sleep(0.01)


def _kill_group(group: int | None) -> None:
    if group is not None:
        with contextlib.suppress(ProcessLookupError, PermissionError):
            os.killpg(group, signal.SIGKILL)


def test_interrupt_stops_the_whole_sky_box_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    for stop in STOPS:  # Like `nohup run_wave.py &` in a script.
        signal.signal(stop, signal.SIG_IGN)
    run_wave.catch_signals()
    assert signal.getsignal(signal.SIGTERM) is signal.default_int_handler
    assert signal.getsignal(signal.SIGHUP) is signal.SIG_IGN
    program = tmp_path / "sky-box"
    program.write_text(
        "#!/bin/sh\n"
        "trap ': > stopped; exit 1' INT\n"
        "echo $$ > group\n"
        # The child reports the start: /bin/sh can lose a SIGINT while it still spawns it.
        f"{shlex.quote(sys.executable)} -c "
        "'import pathlib, time; pathlib.Path(\"started\").touch(); time.sleep(10)'\n"
        "exit 2\n"
    )
    program.chmod(0o755)
    monkeypatch.setattr(run_wave, "SKY_BOX", program)
    box = SkyBox(0, interrupt_grace=2.0, terminate_grace=0.2)
    outcome = []

    def run() -> None:
        with pytest.raises(WaveError, match="without a result") as error:
            box.test(tmp_path, Job(("menu",), 0), [], {"PATH": "/usr/bin:/bin"}, tmp_path / "log")
        outcome.append(error)

    worker = threading.Thread(target=run)
    worker.start()
    group = None
    try:
        _wait_for(tmp_path / "started")
        group = int((tmp_path / "group").read_text())
        box.interrupt()
        worker.join(10)
        assert not worker.is_alive()
        with pytest.raises(ProcessLookupError):
            os.killpg(group, 0)
    finally:
        _kill_group(group)
        worker.join(10)
    assert outcome and (tmp_path / "stopped").exists() and not box.running
    with pytest.raises(WaveError, match="interrupted"):
        box.test(tmp_path, Job(("menu",), 0), [], {}, tmp_path / "log")


def test_interrupt_stops_an_approval_that_is_still_waiting(tmp_path: Path) -> None:
    waiting = "import pathlib, time; pathlib.Path('started').touch(); time.sleep(30)"
    box = SkyBox(
        0, shlex.join([sys.executable, "-c", waiting]), interrupt_grace=2.0, terminate_grace=0.2
    )
    outcome: list[bool] = []
    worker = threading.Thread(
        target=lambda: outcome.append(box.consent(tmp_path, "accessibility", {}))
    )
    worker.start()
    _wait_for(tmp_path / "started")
    box.interrupt()
    worker.join(10)
    assert outcome == [False] and not box.running
    (tmp_path / "started").unlink()
    assert not box.consent(tmp_path, "accessibility", {})
    assert not (tmp_path / "started").exists()


def test_an_approval_that_hangs_is_stopped_with_all_it_started(tmp_path: Path) -> None:
    child = "import time; time.sleep(30)"
    parent = (
        "import pathlib, subprocess, sys; "
        f"child = subprocess.Popen([sys.executable, '-c', {child!r}]); "
        "pathlib.Path('child').write_text(str(child.pid)); child.wait()"
    )
    box = SkyBox(
        0,
        shlex.join([sys.executable, "-c", parent]),
        interrupt_grace=2.0,
        terminate_grace=0.2,
        consent_timeout=2.0,
    )
    started = time.monotonic()
    assert not box.consent(tmp_path, "accessibility", {})
    assert time.monotonic() - started < 15 and not box.running
    with pytest.raises(ProcessLookupError):
        for _ in range(500):
            os.kill(int((tmp_path / "child").read_text()), 0)
            time.sleep(0.01)


def test_interrupt_escalates_when_the_script_survives_sigint_and_sigterm(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    program = tmp_path / "sky-box"
    program.write_text(_stubborn_sky_box())
    program.chmod(0o755)
    monkeypatch.setattr(run_wave, "SKY_BOX", program)
    box = SkyBox(0, interrupt_grace=0.5, terminate_grace=0.5)
    outcome = []

    def run() -> None:
        with pytest.raises(WaveError, match="without a result") as error:
            box.test(tmp_path, Job(("menu",), 0), [], {"PATH": "/usr/bin:/bin"}, tmp_path / "log")
        outcome.append(error)

    worker = threading.Thread(target=run)
    worker.start()
    group = None
    try:
        _wait_for(tmp_path / "started")
        group = int((tmp_path / "group").read_text())
        box.interrupt()
        worker.join(5)
        assert not worker.is_alive(), "interrupt left the process group running"
        with pytest.raises(ProcessLookupError):
            os.killpg(group, 0)
    finally:
        _kill_group(group)
        worker.join(10)
    assert outcome and (tmp_path / "stopped").exists() and not box.running


def test_every_running_virtual_machine_counts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rows = {
        "tart": [{"Running": True}, {"Running": False}],
        "prlctl": [{"status": "running"}, {"status": "suspended"}, {"status": "running"}],
    }

    def output(command: list[str], **_: Any) -> str:
        return json.dumps(rows[Path(command[0]).name])

    monkeypatch.setattr(run_wave.subprocess, "check_output", output)
    monkeypatch.setattr(run_wave.shutil, "which", lambda *_, **__: "/usr/local/bin/prlctl")
    assert SkyBox(0).guests() == 3
    monkeypatch.setattr(run_wave.shutil, "which", lambda *_, **__: None)
    assert SkyBox(0).guests() == 1


def test_second_lane_is_a_temporary_worktree(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    identity = ("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid")
    subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
    commit = ["git", *identity, "commit", "-q", "--no-gpg-sign", "--allow-empty", "-m", "fixture"]
    subprocess.run(commit, cwd=repo, check=True)
    monkeypatch.setattr(run_wave, "ROOT", repo)
    revision = run_wave.git(repo, "rev-parse", "HEAD")
    released = []
    with run_wave.second_lane(tmp_path, revision, released.append) as tree:
        assert run_wave.check_trees([tree], revision, FakeBox(tmp_path)) == []
        app = tmp_path / "app"
        app.write_text("1")
        inputs = {"APP": {"path": str(app), "sha256": run_wave.tree_digest(app)}}
        assert SkyBox(0).changed(tree, revision, inputs) == []
        subprocess.run(commit, cwd=tree, check=True)  # Clean again, at another commit.
        assert SkyBox(0).changed(tree, revision, inputs) == [str(tree)]
        app.write_text("2")
        (tree / "edited").write_text("uncommitted")
        assert SkyBox(0).changed(tree, revision, inputs) == [str(tree), str(app)]
    assert released == [tree] and not tree.exists()
    assert len(run_wave.git(repo, "worktree", "list").splitlines()) == 1


def test_tree_digest_covers_names_modes_links_and_contents(tmp_path: Path) -> None:
    folder = tmp_path / "App.app"
    folder.mkdir()
    (folder / "binary").write_text("1")
    (folder / "link").symlink_to("binary")
    digests = {run_wave.tree_digest(folder)}
    (folder / "binary").chmod(0o755)
    digests.add(run_wave.tree_digest(folder))
    (folder / "binary").write_text("2")
    digests.add(run_wave.tree_digest(folder))
    (folder / "link").unlink()
    (folder / "link").symlink_to("elsewhere")
    digests.add(run_wave.tree_digest(folder))
    (folder / "binary").rename(folder / "renamed")
    digests.add(run_wave.tree_digest(folder))
    assert len(digests) == 5
    with pytest.raises(WaveError):
        run_wave.tree_digest(folder / "missing")


def test_only_a_standalone_arm64_program_can_go_into_a_guest(tmp_path: Path) -> None:
    thin, fat = 0xFEEDFACF, 0xCAFEBABE
    arm64, x86_64 = 0x0100000C, 0x01000007
    program = tmp_path / "program"

    def usable(header: bytes, mode: int = 0o755) -> bool:
        program.write_bytes(header.ljust(5000, b"\0"))
        program.chmod(mode)
        return run_wave.runs_on_arm64(program)

    assert usable(struct.pack("<II", thin, arm64))
    assert not usable(struct.pack("<II", thin, arm64), 0o644)
    assert not usable(struct.pack("<II", thin, x86_64))
    slices = [struct.pack(">IIIII", kind, 0, 0, 0, 0) for kind in (x86_64, arm64)]
    assert usable(struct.pack(">II", fat, 2) + b"".join(slices))
    assert not usable(struct.pack(">II", fat, 1) + slices[0])
    assert not usable(b"#!/bin/sh\nexec node cli.js\n")
    program.write_text("#!/bin/sh\n")
    assert not run_wave.runs_on_arm64(program)


def test_unusable_inputs_are_found_before_any_guest_starts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    app, extension = tmp_path / "Chrome.app", tmp_path / "extension"
    (app / "Contents").mkdir(parents=True)
    (app / "Contents/Info.plist").touch()
    extension.mkdir()
    (extension / "manifest.json").write_text('{"version": "0.4.0"}')
    binary = tmp_path / "browse"
    binary.write_text("#!/bin/sh\necho browse 0.4.0\n")
    binary.chmod(0o755)
    broken = tmp_path / "broken.zip"
    broken.write_text("<html>Not found</html>")
    inputs = {
        name: {"path": str(path), "sha256": name}
        for name, path in {
            run_wave.BROWSE_CHROMIUM: app,
            "MACOS_QA_BROWSE_EXTENSION": extension,
            "MACOS_QA_BROWSE_BINARY": binary,
            "MACOS_QA_CHROMIUM_APP": app,
            "MACOS_QA_ELECTRON_ZIP": broken,
        }.items()
    }
    assert run_wave.unusable_inputs(inputs, ["browse", "dialogs"]) == [
        f"MACOS_QA_BROWSE_BINARY is not a standalone arm64 program: {binary}"
    ]
    monkeypatch.setattr(run_wave, "runs_on_arm64", lambda _: True)
    assert run_wave.unusable_inputs(inputs, ["browse", "dialogs"]) == []
    assert run_wave.unusable_inputs(inputs, ["scroll"]) == [
        f"MACOS_QA_ELECTRON_ZIP is not a zip archive: {broken}"
    ]
    (extension / "manifest.json").write_text('{"version": "0.5.1"}')
    (problem,) = run_wave.unusable_inputs(inputs, ["browse"])
    assert problem == "Browse browse 0.4.0 does not match its extension 0.5.1"
