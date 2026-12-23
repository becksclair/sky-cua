"""Run the macOS release QA suites as one wave on Sky Box guests.

Suites share up to two guests. The few with real time limits then run with no other
suite beside them. A suite that fails gets one more try on a new guest. --benchmark
instead measures each timed suite alone on an otherwise idle host. Suites whose inputs
match an earlier passing wave keep that wave's result. --dry-run prints the whole plan
without starting a guest.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import io
import json
import os
import platform
import re
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tarfile
import threading
import time
import zipfile
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor, wait
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

if not __package__:
    sys.path[0] = str(Path(__file__).resolve().parents[1])

import verify_darwin_release as verify
from _artifact_helpers import canonical_json_bytes, sha256_file
from macos_qa.approve_in_guest import BUSY
from macos_qa.sequence import REPETITIONS

ROOT = Path(__file__).resolve().parents[2]
SKY_BOX = Path.home() / ".agents/skills/sky-box/scripts/sky-box"
SCHEMA = 1

# These also record how long things take. Only a benchmark wave publishes those numbers,
# so only there each of them needs a new guest on an idle host.
TIMED_SUITES = (
    "sequence",
    "checked-effects",
    "effects",
    "fast-actions",
    "operator",
    "appshot-fence",
    "preview-regions",
    "native-timing",
)
# These fail when something takes too long, so no other suite of the wave runs beside them.
TIME_LIMITED_SUITES = ("sequence", "fast-actions", "native-timing")
# These need optimized test binaries, which replace the debug ones in a staged run.
RELEASE_TEST_SUITES = ("operator", "preview-regions")
# One guest, in this order. The first three need an installed app without permissions.
CONSENT_CHAIN = (
    "packaging",
    "upgrade-denied",
    "cua-denied",
    "cua-screen-only",
    "upgrade",
    "cua",
    "launch",
)
SCREEN, ACCESSIBILITY = "screen-recording", "accessibility"
GRANTS = {
    "cua-screen-only": (SCREEN,),
    "upgrade": (SCREEN, ACCESSIBILITY),
    "cua": (SCREEN, ACCESSIBILITY),
    "launch": (SCREEN, ACCESSIBILITY),
}
FUNCTIONAL_SUITES = (
    *CONSENT_CHAIN,
    "appshot",
    "ax-revisions",
    "background_editor",
    "background_only",
    "background_pointer",
    "background_typing",
    "background_web",
    "browse",
    "cold",
    "compact-context",
    "cross-drag",
    "cua-cancellation",
    "dialogs",
    "dialogs-installed",
    "display-recovery",
    "gestures",
    "guidance",
    "indexed",
    "menu",
    "observation",
    "overlay",
    "panel-recovery",
    "presence",
    "preview",
    "scroll",
    "shortcuts",
    "signed-observation",
    "takeover",
    "webkit_foreground",
)
WAVE = (*FUNCTIONAL_SUITES, *TIMED_SUITES)
# Older source probes, and the suites that combine them. Among others they cover native
# clicks, slow reads and the engine checks. Run them with `just verify-macos-smokes`.
# Exclusion only measures captures. Its verdict also needs a recording of the guest's
# display, which Sky Box does not serve. See scanout.py.
# operator-soak is an opt-in standalone stress/soak suite (`just verify-macos-smokes
# operator-soak`), never part of a release or deploy wave.
NOT_IN_WAVE = (
    "all",
    "chromium",
    "electron",
    "engines",
    "exclusion",
    "native",
    "operator-soak",
    "preflight",
    "probes",
    "sampler",
    "upgrade-continuity",
)

REPEATED = ("sequence", "checked-effects", "appshot-fence")

ENGINES = ("MACOS_QA_CHROMIUM_APP", "MACOS_QA_ELECTRON_ZIP")
# Browse needs Chrome for Testing where the other suites need Brave.
BROWSE_CHROMIUM = "MACOS_QA_BROWSE_CHROMIUM_APP"
REQUIRED_INPUTS = {
    **dict.fromkeys(
        (
            "background_pointer",
            "background_web",
            "cold",
            "gestures",
            "native-timing",
            "scroll",
            "shortcuts",
        ),
        ENGINES,
    ),
    "appshot-fence": ("MACOS_QA_FENCE_BASE",),
    "browse": (BROWSE_CHROMIUM, "MACOS_QA_BROWSE_EXTENSION", "MACOS_QA_BROWSE_BINARY"),
    "upgrade": ("MACOS_QA_CODEX_BINARY",),
    "upgrade-denied": ("MACOS_QA_CODEX_BINARY", "MACOS_QA_NODE_ONLY"),
}
OPTIONAL_INPUTS = {
    "browse": ("MACOS_QA_PREVIOUS_ARCHIVE", "MACOS_QA_BRAVE_APP", "MACOS_QA_NODE_ONLY"),
}


def is_tar(path: Path) -> bool:
    return path.is_file() and tarfile.is_tarfile(path)


def runs_on_arm64(path: Path) -> bool:
    """The suites copy the program into the guest, where a launcher script finds nothing."""
    if not path.is_file() or not os.access(path, os.X_OK):
        return False
    with path.open("rb") as program:
        header = program.read(4096)
    if len(header) < 4096:
        return False
    if struct.unpack_from("<I", header) == (0xFEEDFACF,):
        return struct.unpack_from("<I", header, 4) == (ARM64,)
    magic, count = struct.unpack_from(">II", header)
    return magic == 0xCAFEBABE and any(
        struct.unpack_from(">I", header, 8 + 20 * index) == (ARM64,)
        for index in range(min(count, 100))
    )


ARM64 = 0x0100000C  # The processor type in a Mach-O header.

# What an input has to be, by the end of its name.
INPUT_KINDS: dict[str, tuple[str, Callable[[Path], bool]]] = {
    "_APP": ("an application", lambda path: (path / "Contents/Info.plist").is_file()),
    "_ZIP": ("a zip archive", zipfile.is_zipfile),
    "_ARCHIVE": ("a tar archive", is_tar),
    "_FENCE_BASE": ("a tar archive", is_tar),
    "_NODE_ONLY": ("a tar archive", is_tar),
    "_EXTENSION": ("an unpacked extension", lambda path: (path / "manifest.json").is_file()),
    "_BINARY": ("a standalone arm64 program", lambda path: runs_on_arm64(path)),
}
# build.sh falls back to these programs on PATH.
PROGRAMS = {"MACOS_QA_BROWSE_BINARY": "browse", "MACOS_QA_CODEX_BINARY": "codex"}

# Approximate guest seconds from earlier waves. They only balance the lanes and estimate
# the total. No result depends on them.
SECONDS = {
    "appshot-fence": 265,
    "background_editor": 285,
    "background_only": 160,
    "background_pointer": 365,
    "background_typing": 225,
    "background_web": 390,
    "browse": 155,
    "checked-effects": 610,
    "dialogs": 90,
    "effects": 120,
    "fast-actions": 145,
    "gestures": 70,
    "indexed": 75,
    "menu": 140,
    "native-timing": 280,
    "operator": 245,
    "panel-recovery": 355,
    "preview": 140,
    "preview-regions": 175,
    "sequence": 625,
    "shortcuts": 100,
}
FAST_SECONDS = {"sequence": 130, "checked-effects": 110, "appshot-fence": 90}

DONE = ("passed", "reused")
QUIET_LOAD = 0.75  # of the host's cores
QUIET_READINGS = 3
QUIET_INTERVAL = 5
# Sky Box refuses commands for a moment while it parks a guest or ends a stopped run.
BUSY_TRIES = 60
# What an approval may take beyond the wait for a guest.
CONSENT_GRACE = 600


class WaveError(RuntimeError):
    """The wave cannot continue, or a result cannot be trusted."""


# What an unusable host, guest or output looks like to the runner.
FAILURES = (WaveError, OSError, ValueError, subprocess.SubprocessError)


@dataclass(frozen=True)
class Job:
    """Suites that share one Sky Box run."""

    suites: tuple[str, ...]
    seconds: int

    @property
    def chained(self) -> bool:
        return self.suites[0] in CONSENT_CHAIN


@dataclass
class Plan:
    benchmark: bool
    lanes: list[list[Job]]
    # One at a time, after the lanes.
    timed: list[Job]
    suites: dict[str, dict[str, Any]]
    problems: list[str] = field(default_factory=list)

    def summary(self) -> dict[str, Any]:
        def names(status: str) -> list[str]:
            return [name for name, row in self.suites.items() if row["status"] == status]

        lanes = [sum(job.seconds for job in lane) for lane in self.lanes]
        return {
            "benchmark": self.benchmark,
            "functional_lanes": [[asdict(job) for job in lane] for lane in self.lanes],
            "alone": [suite for job in self.timed for suite in job.suites],
            "fresh": names("planned"),
            "reused": names("reused"),
            "not_in_wave": list(NOT_IN_WAVE),
            "estimated_guest_seconds": max(lanes, default=0)
            + sum(job.seconds for job in self.timed),
            "problems": self.problems,
        }


def tree_digest(path: Path) -> str:
    """Hash a file, or every name, link and file in a folder."""
    if path.is_file():
        return sha256_file(path)
    if not path.is_dir():
        raise WaveError(f"missing file or folder: {path}")
    rows = []
    for item in sorted(path.rglob("*")):
        name = str(item.relative_to(path))
        if item.is_symlink():
            rows.append([name, "link", os.readlink(item)])
        elif item.is_file():
            rows.append([name, oct(item.stat().st_mode & 0o777), sha256_file(item)])
    return hashlib.sha256(canonical_json_bytes(rows)).hexdigest()


def write_json(path: Path, value: Any) -> None:
    pending = path.with_suffix(".pending")
    pending.write_text(json.dumps(value, indent=2) + "\n")
    pending.replace(path)


def git(tree: Path, *args: str) -> str:
    return subprocess.check_output(["git", "-C", str(tree), *args], text=True).strip()


class SkyBox:
    """Everything the wave asks of the host. Tests replace it."""

    def __init__(
        self,
        queue_wait: int,
        consent_command: str | None = None,
        *,
        interrupt_grace: float = 5.0,
        terminate_grace: float = 1.0,
        consent_timeout: float | None = None,
    ):
        self.queue_wait = queue_wait
        self.consent_command = consent_command
        self.interrupt_grace = interrupt_grace
        self.terminate_grace = terminate_grace
        self.consent_timeout = consent_timeout or queue_wait + CONSENT_GRACE
        self.stopped = threading.Event()
        self.guard = threading.Lock()
        self.running: set[subprocess.Popen[str]] = set()

    def test(
        self, tree: Path, job: Job, args: list[str], env: dict[str, str], log: Path
    ) -> dict[str, Any]:
        command = [SKY_BOX, "--wait", str(self.queue_wait), "test", "--", *job.suites, *args]
        for _ in range(BUSY_TRIES):
            with log.open("w") as out:
                with self.guard:
                    if self.stopped.is_set():
                        raise WaveError("interrupted")
                    # In its own session, so that interrupt() is the only way to stop it.
                    run = subprocess.Popen(
                        command,
                        cwd=tree,
                        env=env,
                        stdout=subprocess.PIPE,
                        stderr=out,
                        text=True,
                        start_new_session=True,
                    )
                    self.running.add(run)
                try:
                    stdout, _ = run.communicate()
                except BaseException:
                    self._stop(run)
                    with contextlib.suppress(subprocess.TimeoutExpired):
                        run.wait(timeout=self.terminate_grace)
                    raise
                finally:
                    with self.guard:
                        self.running.discard(run)
                out.write(stdout)
            try:
                return json.loads(stdout.splitlines()[-1])
            except (IndexError, ValueError):
                if not any(reason in log.read_text() for reason in BUSY):
                    raise WaveError(
                        f"Sky Box exited {run.returncode} without a result. See {log}"
                    ) from None
            self.sleep(2)
        raise WaveError(f"Sky Box is still busy in {tree}")

    def interrupt(self) -> None:
        """Stop the running suites and start no others. Their guests still need a release."""
        with self.guard:
            self.stopped.set()
            running = list(self.running)
        self._stop_all(running)

    def _stop(self, run: subprocess.Popen[str]) -> None:
        self._stop_all([run])

    def _stop_all(self, runs: list[subprocess.Popen[str]]) -> None:
        """Escalate until the whole sessions are gone, not just their leaders.

        A shell can miss a SIGINT while spawning or reaping a foreground child, and a
        trap may run without exiting. Waiting on SIGINT alone would leave a session
        running after the wave has moved on.
        """
        pending = list(runs)
        for stop, grace in (
            (signal.SIGINT, self.interrupt_grace),
            (signal.SIGTERM, self.terminate_grace),
            (signal.SIGKILL, None),
        ):
            for run in pending:
                # macOS refuses the signal if only an ended process is left to receive it.
                with contextlib.suppress(ProcessLookupError, PermissionError):
                    os.killpg(run.pid, stop)
            if grace is None:
                break
            pending = self._wait_groups(pending, grace)
            if not pending:
                return
        self._wait_groups(pending, self.terminate_grace)

    @classmethod
    def _wait_groups(
        cls, runs: list[subprocess.Popen[str]], timeout: float
    ) -> list[subprocess.Popen[str]]:
        deadline = time.monotonic() + timeout
        pending = list(runs)
        while pending:
            pending = [run for run in pending if cls._group_alive(run.pid)]
            if not pending or time.monotonic() >= deadline:
                break
            time.sleep(0.01)
        return pending

    @staticmethod
    def _group_alive(pgid: int) -> bool:
        try:
            os.killpg(pgid, 0)
        except ProcessLookupError:
            return False
        except PermissionError:
            # macOS reports EPERM once only an ended process remains in the group.
            return False
        return True

    def changed(self, tree: Path, revision: str, inputs: dict[str, dict[str, str]]) -> list[str]:
        """Which inputs of a finished run no longer match what the wave recorded."""
        moved = git(tree, "rev-parse", "HEAD") != revision or git(tree, "status", "--porcelain")
        paths = [str(tree)] if moved else []
        return paths + [
            row["path"]
            for row in inputs.values()
            if tree_digest(Path(row["path"])) != row["sha256"]
        ]

    def command(self, tree: Path, *args: str) -> subprocess.CompletedProcess[str]:
        """Run a short Sky Box command, after any operation that is still ending."""
        for _ in range(BUSY_TRIES):
            run = subprocess.run(
                [SKY_BOX, *args],
                cwd=tree,
                capture_output=True,
                text=True,
                start_new_session=True,  # Ctrl-C must not cut a release short.
            )
            if not any(reason in run.stderr for reason in BUSY):
                return run
            self.sleep(2)
        raise WaveError(f"Sky Box is still busy in {tree}")

    def lease(self, tree: Path) -> str | None:
        run = self.command(tree, "status")
        if run.returncode == 0:
            return json.loads(run.stdout)["lease_id"]
        if "has no leased guest" in run.stderr:
            return None
        raise WaveError(f"cannot read the guest lease of {tree}: {run.stderr.strip()}")

    def release(self, tree: Path) -> None:
        if lease := self.lease(tree):
            run = self.command(tree, "release", "--lease", lease)
            if run.returncode:
                raise WaveError(f"cannot release the guest of {tree}: {run.stderr.strip()}")

    def consent(self, tree: Path, grant: str, env: dict[str, str]) -> bool:
        """Approve the app in this worktree's guest. `env` is that of the suite that needs it."""
        if not self.consent_command:
            return False
        command = [*shlex.split(self.consent_command), grant]
        with self.guard:
            if self.stopped.is_set():
                return False
            # It may wait a long time for a parked guest, or hang. Its own session lets
            # both the timeout and interrupt() stop everything it started.
            run = subprocess.Popen(
                command, cwd=tree, env=env, stdout=sys.stderr, text=True, start_new_session=True
            )
            self.running.add(run)
        try:
            return run.wait(timeout=self.consent_timeout) == 0
        except subprocess.TimeoutExpired:
            print(f"The approval of {grant} timed out", file=sys.stderr, flush=True)
            self._stop(run)
            return False
        finally:
            with self.guard:
                self.running.discard(run)

    def guests(self) -> int:
        """Running virtual machines, including those that Sky Box did not start."""
        command = ["/opt/homebrew/bin/tart", "list", "--source", "local", "--format", "json"]
        rows = json.loads(subprocess.check_output(command, timeout=30))
        count = sum(row["Running"] for row in rows)
        if parallels := shutil.which("prlctl", path=f"{os.environ['PATH']}:/usr/local/bin"):
            command = [parallels, "list", "--all", "--output", "name,status", "--json"]
            rows = json.loads(subprocess.check_output(command, timeout=30))
            count += sum(row["status"] == "running" for row in rows)
        return count

    def load(self) -> float:
        """Recent load as a share of the host's cores."""
        return os.getloadavg()[0] / (os.cpu_count() or 1)

    def sleep(self, seconds: float) -> None:
        time.sleep(seconds)


def catch_signals() -> None:
    """Treat each stop request like Ctrl-C.

    A shell starts background jobs with SIGINT ignored, and children inherit that. With a
    handler here, a Sky Box run starts with the default action and can be interrupted.
    """
    for stop in (signal.SIGINT, signal.SIGTERM):
        signal.signal(stop, signal.default_int_handler)
    if signal.getsignal(signal.SIGHUP) is not signal.SIG_IGN:  # nohup asks to survive it.
        signal.signal(signal.SIGHUP, signal.default_int_handler)


def hold_signals() -> None:
    """Let the cleanup finish. Ignoring them outright would also deafen every child."""
    for stop in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(stop, lambda *_: None)


def host_conditions() -> dict[str, Any]:
    """What else decides a result. An unknown value never matches an earlier wave."""
    image = None
    with contextlib.suppress(OSError):
        source = (SKY_BOX.parent / "tart_guest.py").read_text()
        if match := re.search(r'^BASE = "([^"]+@sha256:[0-9a-f]{64})"', source, re.M):
            image = match[1]
    model = None
    with contextlib.suppress(OSError, subprocess.SubprocessError):
        model = subprocess.check_output(["sysctl", "-n", "hw.model"], text=True).strip()
    return {"guest_image": image, "host": [model, platform.mac_ver()[0]] if model else None}


def declared_inputs(suite: str) -> tuple[str, ...]:
    return (*REQUIRED_INPUTS.get(suite, ()), *OPTIONAL_INPUTS.get(suite, ()))


def gather_inputs(environ: dict[str, str]) -> dict[str, dict[str, str]]:
    """Find and digest each external input that is set."""
    found = {}
    for name in sorted({name for suite in WAVE for name in declared_inputs(suite)}):
        value = environ.get(name) or shutil.which(PROGRAMS.get(name, ""))
        if value:
            path = Path(value).resolve()
            found[name] = {"path": str(path), "sha256": tree_digest(path)}
    return found


def verify_archive(archive: Path, expected: str, revision: str) -> dict[str, Any]:
    """The archive's own report, with the harness that this checkout will run."""
    output = io.StringIO()
    with contextlib.redirect_stdout(output):
        verify.main(["--archive", str(archive), "--expected", expected])
    report = json.loads(output.getvalue())
    if "first_mismatch" in report:
        raise WaveError(f"archive verification failed: {report['first_mismatch']}")
    current = verify.qa_inputs(revision)
    if report["sources"] != current["sources"]:
        producer = report["producer_commit"]
        raise WaveError(
            f"the archive was built from other Rust sources. Run the wave from {producer}, "
            "or from a commit that changes only the harness"
        )
    return {**report, **current}


def load_baseline(path: Path) -> dict[str, Any]:
    baseline = json.loads(path.read_bytes())
    if not isinstance(baseline, dict) or baseline.get("schema_version") != SCHEMA:
        raise WaveError(f"not a wave summary with schema {SCHEMA}: {path}")
    if not all(isinstance(baseline.get(k), dict) for k in ("archive", "conditions", "suites")):
        raise WaveError(f"incomplete wave summary: {path}")
    if baseline["archive"].get("release_eligible") is not True:
        raise WaveError("the earlier wave has no verified archive")
    return {**baseline, "path": str(path.resolve())}


def reuse_blockers(
    suite: str,
    row: dict[str, Any],
    baseline: dict[str, Any],
    comparison: dict[str, Any],
    conditions: dict[str, Any],
) -> list[str]:
    """Every reason that an earlier result cannot stand in for a new run."""
    earlier = baseline["suites"].get(suite) or {}
    if earlier.get("status") not in ("passed", "reused"):
        return [f"the earlier wave has no passing result ({earlier.get('status', 'missing')})"]
    reasons = list(comparison["required_suites"].get(suite, ()))
    # More repetitions of the same schedule prove at least as much.
    if (earlier.get("repetitions") or 0) < (row["repetitions"] or 0):
        reasons.append(f"needs {row['repetitions']} repetitions, not {earlier.get('repetitions')}")
    if row["phase"] == "timed" != earlier.get("phase"):
        reasons.append("the earlier wave did not measure it on an idle host")
    if earlier.get("inputs") != row["inputs"]:
        reasons.append("external inputs differ")
    known = ("guest_image", "host") if suite in TIMED_SUITES else ("guest_image",)
    for name in known:
        if not conditions[name] or baseline["conditions"].get(name) != conditions[name]:
            reasons.append(f"{name} differs or is unknown")
    try:
        if tree_digest(Path(earlier["evidence"])) != earlier["evidence_sha256"]:
            reasons.append("the earlier evidence changed")
    except (KeyError, OSError, WaveError):
        reasons.append("the earlier evidence is missing")
    return reasons


def decide(
    archive: dict[str, Any] | None,
    inputs: dict[str, dict[str, str]],
    conditions: dict[str, Any],
    baseline: dict[str, Any] | None = None,
    only: tuple[str, ...] = (),
    *,
    benchmark: bool = False,
) -> dict[str, dict[str, Any]]:
    """Choose for each suite whether it runs, and say why."""
    comparison = None
    if archive and baseline:
        comparison = verify.compare_components(baseline["archive"], archive)
    repetitions = REPETITIONS["benchmark" if benchmark else "fast"]

    def phase(suite: str) -> str:
        if benchmark and suite in TIMED_SUITES:
            return "timed"
        return "alone" if suite in TIME_LIMITED_SUITES else "shared"

    def planned(suite: str, *reasons: str) -> dict[str, Any]:
        return {
            "status": "planned",
            "phase": phase(suite),
            "reasons": [*reasons],
            "repetitions": repetitions if suite in REPEATED else None,
            "inputs": {k: inputs[k]["sha256"] for k in declared_inputs(suite) if k in inputs},
        }

    rows = {suite: planned(suite) for suite in WAVE}
    for suite, row in rows.items():
        if only and suite not in only:
            row.update(status="not-selected", reasons=["left out with --only"])
            continue
        if baseline and comparison:
            reasons = reuse_blockers(suite, row, baseline, comparison, conditions)
            if not reasons:
                # The earlier archive digest, run ID and evidence stay with the result.
                rows[suite] = {
                    **baseline["suites"][suite],
                    "status": "reused",
                    "reasons": ["every input matches the earlier result"],
                    "reused_from": baseline["path"],
                }
                continue
        else:
            reasons = ["no earlier wave and archive to compare"]
        row["reasons"] = reasons

    # An approval needs the app that upgrade-denied installs in the same guest.
    needed = [suite for suite in GRANTS if rows[suite]["status"] == "planned"]
    if needed and rows["upgrade-denied"]["status"] != "planned":
        reason = f"installs the app for {', '.join(needed)}"
        rows["upgrade-denied"] = planned("upgrade-denied", reason)
    return rows


def arrange(fresh: list[str], guests: int, seconds: Callable[[str], int]) -> list[list[Job]]:
    """Split the suites over the guests, longest first, in as few runs as possible."""
    chain = [suite for suite in CONSENT_CHAIN if suite in fresh]
    rest = [s for s in WAVE if s in fresh and s not in CONSENT_CHAIN]
    lanes: list[list[str]] = [[] for _ in range(guests)]
    # The chain needs a guest that nothing has changed, so it opens the last lane. The
    # suites that compile this checkout share the first one, where the build is warm.
    lanes[-1] += chain
    lanes[0] += [s for s in rest if verify.SUITES[s].source]
    for suite in sorted(
        (s for s in rest if not verify.SUITES[s].source), key=lambda s: (-seconds(s), s)
    ):
        min(lanes, key=lambda lane: sum(map(seconds, lane))).append(suite)

    plan = []
    for lane in filter(None, lanes):
        groups: list[tuple[str, ...]] = [(s,) for s in lane if s in CONSENT_CHAIN]
        # Browse stages another browser under the variable that the others use.
        for apart in (RELEASE_TEST_SUITES, REPEATED, ("browse",)):
            groups.append(tuple(s for s in lane if s in apart))
        placed = {suite for group in groups for suite in group}
        groups.append(tuple(s for s in lane if s not in placed))
        groups = [group for group in groups if group]
        plan.append([Job(group, sum(map(seconds, group))) for group in groups])
    return plan


def schedule(
    fresh: list[str], guests: int, *, benchmark: bool = False
) -> tuple[list[list[Job]], list[Job]]:
    """The jobs that share the guests, and then those that run one at a time."""
    estimates = SECONDS if benchmark else SECONDS | FAST_SECONDS

    def seconds(suite: str) -> int:
        return estimates.get(suite, 25)

    alone = TIMED_SUITES if benchmark else TIME_LIMITED_SUITES
    shared = [suite for suite in fresh if suite not in alone]
    return arrange(shared, guests, seconds), [
        Job((suite,), seconds(suite)) for suite in alone if suite in fresh
    ]


def make_plan(
    rows: dict[str, dict[str, Any]],
    inputs: dict[str, Any],
    guests: int,
    *,
    benchmark: bool = False,
) -> Plan:
    fresh = [suite for suite in WAVE if rows[suite]["status"] == "planned"]
    lanes, alone = schedule(fresh, guests, benchmark=benchmark)
    plan = Plan(benchmark, lanes, alone, rows)
    missing: dict[str, list[str]] = {}
    for suite in fresh:
        for name in REQUIRED_INPUTS.get(suite, ()):
            if name not in inputs:
                missing.setdefault(name, []).append(suite)
    plan.problems += [f"{name} is missing for {', '.join(s)}" for name, s in missing.items()]
    plan.problems += unusable_inputs(inputs, fresh)
    return plan


def unusable_inputs(inputs: dict[str, Any], fresh: list[str]) -> list[str]:
    """Inputs that would fail a suite many minutes into the wave."""
    used = {name for suite in fresh for name in declared_inputs(suite) if name in inputs}
    problems = []
    for name in sorted(used):
        path = Path(inputs[name]["path"])
        kind = next((k for suffix, k in INPUT_KINDS.items() if name.endswith(suffix)), None)
        if kind and not kind[1](path):
            problems.append(f"{name} is not {kind[0]}: {path}")
    if {"MACOS_QA_BROWSE_BINARY", "MACOS_QA_BROWSE_EXTENSION"} <= used and not problems:
        binary, extension = (
            Path(inputs[f"MACOS_QA_BROWSE_{name}"]["path"]) for name in ("BINARY", "EXTENSION")
        )
        try:
            found = subprocess.check_output([binary, "--version"], text=True, timeout=20).split()
            wanted = json.loads((extension / "manifest.json").read_bytes())["version"]
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
            return [*problems, f"cannot compare the Browse versions: {error}"]
        if wanted not in found:
            problems.append(f"Browse {' '.join(found)} does not match its extension {wanted}")
    return problems


def job_environment(
    job: Job, archive: Path, inputs: dict[str, dict[str, str]], *, solo: bool
) -> dict[str, str]:
    """Only the inputs that these suites declare. A stray variable changes what is staged."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("MACOS_QA_")}
    env.update(MACOS_QA_SUITE=" ".join(job.suites), MACOS_QA_ARCHIVE=str(archive))
    for suite in job.suites:
        for name in declared_inputs(suite):
            if name in inputs:
                target = "MACOS_QA_CHROMIUM_APP" if name == BROWSE_CHROMIUM else name
                env[target] = inputs[name]["path"]
    if solo:
        env["SKY_BOX_MAX_GUESTS"] = "1"
    return env


class Wave:
    def __init__(
        self,
        plan: Plan,
        box: SkyBox,
        output: Path,
        *,
        archive: Path,
        report: dict[str, Any],
        revision: str,
        inputs: dict[str, dict[str, str]],
        conditions: dict[str, Any],
        quiet_wait: int = 1800,
    ):
        self.plan = plan
        self.box = box
        self.output = output
        self.archive = archive
        self.inputs = inputs
        self.quiet_wait = quiet_wait
        self.lock = threading.Lock()
        self.logs = 0
        # The first try of every suite that got a second one.
        self.earlier: dict[str, dict[str, Any]] = {}
        self.summary: dict[str, Any] = {
            "schema_version": SCHEMA,
            "benchmark": plan.benchmark,
            "state": "running",
            "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "revision": revision,
            "archive": report,
            "conditions": conditions,
            "plan": plan.summary(),
            "suites": plan.suites,
            "retried": self.earlier,
            "errors": [],
        }

    def record(self, suites: tuple[str, ...], status: str, reason: str, **facts: Any) -> None:
        with self.lock:
            for suite in suites:
                self.summary["suites"][suite].update(status=status, reasons=[reason], **facts)
            self.save()
            self.say(f"{', '.join(suites)}: {status} ({reason})")

    def error(self, message: str) -> None:
        with self.lock:
            self.summary["errors"].append(message)
            self.save()
            self.say(f"error: {message}")

    def say(self, message: str) -> None:
        # The terminal may be gone. The record still has to be finished.
        with contextlib.suppress(OSError):
            print(message, file=sys.stderr, flush=True)

    def save(self) -> None:
        write_json(self.output / "wave.json", self.summary)

    def execute(self, tree: Path, job: Job, *, solo: bool = False) -> bool:
        """Run one job and judge each of its suites by its own evidence.

        `solo` also rejects a result if any other guest on the host ran beside it.
        """
        with self.lock:
            self.logs += 1
            log = self.output / f"{self.logs:02}-{job.suites[0]}.log"
        repetitions = self.summary["suites"][job.suites[0]]["repetitions"]
        args = ["--repetitions", str(repetitions)] if repetitions else []
        env = job_environment(job, self.archive, self.inputs, solo=solo)
        declared = {name for suite in job.suites for name in declared_inputs(suite)}
        inputs = {name: row for name, row in self.inputs.items() if name in declared}
        try:
            report = (self.alone if solo else self.box.test)(tree, job, args, env, log)
            if changed := self.box.changed(tree, self.summary["revision"], inputs):
                raise WaveError(f"changed during the run: {', '.join(changed)}")
            results = self.judge(job, report)
        except (*FAILURES, KeyError, TypeError) as error:
            self.record(job.suites, "failed", str(error) or type(error).__name__, log=str(log))
            return False
        for suite, (problem, evidence, seconds) in results.items():
            facts = {
                "archive_sha256": self.summary["archive"]["sha256"],
                "evidence": str(evidence),
                "evidence_sha256": tree_digest(evidence) if evidence.is_dir() else None,
                "run_id": report["run_id"],
                "seconds": seconds or report.get("seconds", {}).get("guest"),
                "log": str(log),
            }
            first = self.earlier.get(suite, {}).get("status")
            passed = "passed on the second try" if first == "failed" else "ran"
            self.record((suite,), "failed" if problem else "passed", problem or passed, **facts)
        return not any(problem for problem, _, _ in results.values())

    def halt(self) -> None:
        hold_signals()
        self.box.interrupt()

    def alone(self, *run: Any) -> dict[str, Any]:
        """Run a measurement and reject it if another guest was awake at any point."""
        peak = 0
        unreadable = None
        with ThreadPoolExecutor(max_workers=1) as pool:
            test = pool.submit(self.box.test, *run)
            try:
                while not wait([test], timeout=5).done:
                    try:
                        peak = max(peak, self.box.guests())
                    except FAILURES as error:
                        unreadable = error  # Keep waiting here, where a stop request is heard.
            except KeyboardInterrupt:
                self.halt()
                raise
        if unreadable:
            raise WaveError(f"cannot tell which guests ran beside this: {unreadable}")
        if max(peak, self.box.guests()) > 1:
            raise WaveError("another guest ran beside this measurement")
        return test.result()

    def judge(
        self, job: Job, report: dict[str, Any]
    ) -> dict[str, tuple[str | None, Path, float | None]]:
        if report["revision"] != self.summary["revision"]:
            raise WaveError("the worktree changed its commit during the wave")
        folder = Path(report["evidence"]) / "evidence"
        passed = report["state"] == "passed" and report.get("exit_code") == 0
        batch = {}
        if len(job.suites) > 1:
            with contextlib.suppress(OSError):
                batch = json.loads((folder / "suites.json").read_bytes())
        results: dict[str, tuple[str | None, Path, float | None]] = {}
        for suite in job.suites:
            evidence, seconds, problem = folder, None, None
            if len(job.suites) > 1:
                evidence = folder / suite
                row = batch.get(suite, {"status": "left no result"})
                seconds = row.get("seconds")
                problem = None if row["status"] == "PASS" else row["status"]
            elif not passed:
                problem = f"exited {report.get('exit_code')}"
            results[suite] = (problem or self.receipt(suite, evidence), evidence, seconds)
        if not passed and not any(problem for problem, _, _ in results.values()):
            raise WaveError(f"the batch exited {report.get('exit_code')} with no failing suite")
        return results

    def receipt(self, suite: str, evidence: Path) -> str | None:
        """Bind the run to this archive with the digest that the guest computed."""
        if not evidence.is_dir():
            return "left no evidence"
        path = evidence / "archive.json"
        if not path.is_file():
            # panel-recovery takes the overlay host out of the archive on the Mac.
            expected = verify.SUITES[suite].archive and suite != "panel-recovery"
            return "left no archive receipt" if expected else None
        receipt = json.loads(path.read_bytes())
        for name in ("sha256", "producer_commit", "release_eligible"):
            if receipt.get(name) != self.summary["archive"][name]:
                return f"archive receipt mismatch: {name}"
        return None

    def lane(self, tree: Path, jobs: list[Job]) -> None:
        """Run one guest's jobs in order. The guest is gone when this returns."""
        granted: set[str] = set()
        broken = None
        chained = False
        try:
            for job in jobs:
                if self.box.stopped.is_set():
                    return
                if chained and not job.chained:
                    self.box.release(tree)  # The chain leaves an install and its approvals.
                chained = job.chained
                if chained:
                    if broken:
                        self.record(job.suites, "blocked", f"{broken} failed on this guest")
                        continue
                    wanted = [g for g in GRANTS.get(job.suites[0], ()) if g not in granted]
                    env = job_environment(job, self.archive, self.inputs, solo=False)
                    for grant in wanted:
                        if self.box.stopped.is_set():
                            return
                        if not self.box.consent(tree, grant, env):
                            break
                        granted.add(grant)
                    if not granted.issuperset(GRANTS.get(job.suites[0], ())):
                        self.record(job.suites, "needs-consent", f"no one approved {wanted[0]}")
                        continue
                if not self.execute(tree, job):
                    broken = job.suites[0]
                    self.box.release(tree)  # The next job starts on a clean guest.
        finally:
            self.box.release(tree)

    def shared(self, trees: list[Path], lanes_of_jobs: list[list[Job]]) -> None:
        with ThreadPoolExecutor(max_workers=max(1, len(trees))) as pool:
            lanes = [
                pool.submit(self.lane, tree, jobs)
                for tree, jobs in zip(trees, lanes_of_jobs, strict=False)
            ]
            try:
                wait(lanes)
            except KeyboardInterrupt:
                self.halt()
                raise
        # Every lane has finished and released its guest here.
        for number, result in enumerate(lanes, 1):
            if failure := result.exception():
                self.error(f"lane {number}: {failure}")

    def disturbance(self) -> str | None:
        """Wait until nothing on the host can affect a measurement, or say what does."""
        readings = waited = 0
        while readings < QUIET_READINGS:
            try:
                calm = self.box.guests() == 0 and self.box.load() < QUIET_LOAD
            except FAILURES as error:
                return f"cannot tell whether the host is quiet: {error}"
            readings = readings + 1 if calm else 0
            if readings < QUIET_READINGS:
                if waited >= self.quiet_wait:
                    return "the host never became quiet"
                self.box.sleep(QUIET_INTERVAL)
                waited += QUIET_INTERVAL
        return None

    def alone_in_turn(self, tree: Path, jobs: list[Job]) -> None:
        """Run jobs one at a time. A benchmark also needs a new guest on an idle host."""
        rows = self.summary["suites"]
        jobs = [job for job in jobs if rows[job.suites[0]]["status"] == "planned"]
        if self.summary["errors"]:
            for job in jobs:
                self.record(job.suites, "blocked", "an earlier guest is still running")
            return
        if not self.plan.benchmark:
            # A busy host can only make a time limit harder to meet, so a pass stands.
            self.shared([tree], [jobs])
            return
        reason = None
        for job in jobs:
            reason = reason or self.disturbance()
            if reason:
                self.record(job.suites, "blocked", reason)
                continue
            try:
                self.execute(tree, job, solo=True)
            finally:
                try:
                    self.box.release(tree)
                except FAILURES as error:
                    self.error(str(error))
                    reason = "an earlier guest is still running"

    def run(self, trees: list[Path], main_tree: Path) -> int:
        self.save()
        try:
            self.shared(trees, self.plan.lanes)
            self.alone_in_turn(main_tree, self.plan.timed)
            if not self.summary["errors"] and (again := self.second_try()):
                trees = trees or [main_tree]
                lanes, alone = schedule(again, len(trees), benchmark=self.plan.benchmark)
                self.shared(trees, lanes)
                self.alone_in_turn(main_tree, alone)
        except KeyboardInterrupt:
            self.halt()
            self.error("interrupted")
            for tree in {*trees, main_tree}:  # The request may have cut a release short.
                try:
                    self.box.release(tree)
                except FAILURES as error:
                    self.error(str(error))
        return self.finish()

    def second_try(self) -> list[str]:
        """Plan every failed suite once more, and keep what its first try left behind."""
        rows = self.summary["suites"]
        again = [suite for suite, row in rows.items() if row["status"] == "failed"]
        if set(again) & set(CONSENT_CHAIN):
            again += [s for s in CONSENT_CHAIN if rows[s]["status"] == "blocked"]
        if set(again) & GRANTS.keys():
            again.append("upgrade-denied")  # It installs the app that they need approved.
        again = [suite for suite in WAVE if suite in again]
        for suite in again:
            self.earlier[suite] = dict(rows[suite])
            for fact in ("evidence", "evidence_sha256", "run_id", "seconds", "log"):
                rows[suite].pop(fact, None)
            self.record((suite,), "planned", "second try on a new guest")
        return again

    def finish(self) -> int:
        statuses = {row["status"] for row in self.summary["suites"].values()}
        if self.summary["errors"] or "failed" in statuses:
            state, code = "failed", 1
        elif statuses <= set(DONE):
            state, code = "passed", 0
        else:
            state, code = "incomplete", 3
        self.summary["state"] = state
        self.summary["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        self.save()
        return code


def check_trees(trees: list[Path], revision: str, box: SkyBox) -> list[str]:
    problems = []
    for tree in trees:
        if git(tree, "rev-parse", "HEAD") != revision:
            problems.append(f"{tree} is not at {revision}")
        if git(tree, "status", "--porcelain"):
            problems.append(f"{tree} has uncommitted changes")
        try:
            if box.lease(tree):
                problems.append(f"{tree} already has a guest. Release it first")
        except FAILURES as error:
            problems.append(f"Sky Box is unavailable: {error}")
    return problems


@contextlib.contextmanager
def second_lane(output: Path, revision: str, release: Callable[[Path], None]) -> Iterator[Path]:
    """A temporary worktree, because Sky Box leases one guest per worktree."""
    tree = output / "lane-2"
    git(ROOT, "worktree", "add", "--detach", str(tree), revision)
    try:
        yield tree
    finally:
        release(tree)
        git(ROOT, "worktree", "remove", "--force", str(tree))


def parse(argv: list[str] | None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0] if __doc__ else None)
    parser.add_argument("--archive", type=Path, help="Darwin archive under test")
    parser.add_argument(
        "--expected", default="HEAD", help="release tag or commit of the archive (default: HEAD)"
    )
    parser.add_argument(
        "--benchmark",
        action="store_true",
        help=f"run {REPETITIONS['benchmark']} repetitions on {', '.join(REPEATED)} for statistical tails "
        f"(default: {REPETITIONS['fast']}), and each timed suite on an idle host",
    )
    parser.add_argument(
        "--reuse-from",
        type=Path,
        metavar="WAVE",
        help="wave.json of an earlier wave. Its results stand where every input matches",
    )
    parser.add_argument(
        "--max-functional-guests",
        type=int,
        choices=(1, 2),
        default=2,
        help="guests that the suites share (default: 2)",
    )
    parser.add_argument(
        "--lane",
        type=Path,
        metavar="WORKTREE",
        help="worktree for the second guest (default: a temporary one)",
    )
    parser.add_argument(
        "--only",
        action="append",
        default=[],
        choices=WAVE,
        metavar="SUITE",
        help="run only this suite (repeatable). The wave then stays incomplete",
    )
    parser.add_argument(
        "--consent-command",
        metavar="COMMAND",
        default=shlex.join([sys.executable, str(ROOT / "scripts/macos_qa/approve_in_guest.py")]),
        help=f"approves the app in the guest. Gets {SCREEN} or {ACCESSIBILITY} as an argument "
        "(default: approve_in_guest.py)",
    )
    parser.add_argument("--output", type=Path, help="new folder for wave.json and the logs")
    parser.add_argument("--queue-wait", type=int, default=1800, help="seconds to wait for a guest")
    parser.add_argument(
        "--quiet-wait", type=int, default=1800, help="seconds a benchmark waits for quiet"
    )
    parser.add_argument("--dry-run", action="store_true", help="print the plan and stop")
    parser.add_argument("--json", action="store_true", help="print JSON instead of text")
    args = parser.parse_args(argv)
    if not args.archive and not args.dry_run:
        parser.error("--archive is required unless --dry-run is given")
    if args.lane and args.max_functional_guests == 1:
        parser.error("--lane needs two functional guests")
    return args


def describe(plan: dict[str, Any], suites: dict[str, dict[str, Any]]) -> str:
    kind = "benchmark" if plan["benchmark"] else "default"
    lines = [f"wave: {kind}, about {plan['estimated_guest_seconds'] // 60} guest minutes"]
    for number, lane in enumerate(plan["functional_lanes"], 1):
        lines.append(f"guest {number}: " + " | ".join(" ".join(job["suites"]) for job in lane))
    lines.append("then alone: " + (" | ".join(plan["alone"]) or "nothing"))
    groups: dict[str, list[str]] = {}
    for name, row in suites.items():
        groups.setdefault(f"{row['status']} ({'; '.join(row['reasons'])})", []).append(name)
    lines += [f"{outcome}: {', '.join(names)}" for outcome, names in groups.items()]
    lines.append(f"not in the wave: {', '.join(plan['not_in_wave'])}")
    return "\n".join([*lines, *(f"problem: {problem}" for problem in plan["problems"])])


def main(argv: list[str] | None = None, box: SkyBox | None = None) -> int:
    args = parse(argv)
    box = box or SkyBox(args.queue_wait, args.consent_command)
    try:
        revision = git(ROOT, "rev-parse", "HEAD")
        archive = args.archive.resolve() if args.archive else None
        expected = revision if args.expected == "HEAD" else args.expected
        report = verify_archive(archive, expected, revision) if archive else None
        baseline = load_baseline(args.reuse_from) if args.reuse_from else None
        inputs = gather_inputs(dict(os.environ))
        conditions = host_conditions()
        rows = decide(
            report,
            inputs,
            conditions,
            baseline,
            tuple(args.only),
            benchmark=args.benchmark,
        )
        plan = make_plan(rows, inputs, args.max_functional_guests, benchmark=args.benchmark)
        lanes = [ROOT, *([args.lane.resolve()] if args.lane else [])]
        if len(set(lanes)) < len(lanes):
            plan.problems.append("--lane must name another worktree")
        plan.problems += check_trees(lanes, revision, box)
    except FAILURES as error:
        print(f"run_wave: {error}", file=sys.stderr)
        return 2

    if args.dry_run or plan.problems:
        result = {
            "schema_version": SCHEMA,
            "state": "planned",
            "revision": revision,
            "archive": report,
            "conditions": conditions,
            "plan": plan.summary(),
            "suites": rows,
        }
        print(json.dumps(result, indent=2) if args.json else describe(plan.summary(), rows))
        return 0 if args.dry_run else 2

    assert archive and report
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    output = args.output or Path.home() / ".local/state/sky-cua/waves" / stamp
    output = output.resolve()
    if output.is_relative_to(ROOT):
        print("run_wave: keep the evidence outside the checkout", file=sys.stderr)
        return 2
    output.mkdir(parents=True, mode=0o700)
    # A build in the checkout must not replace the archive halfway through the wave.
    archive = Path(shutil.copy(archive, output))
    if sha256_file(archive) != report["sha256"]:
        print("run_wave: the archive changed after its verification", file=sys.stderr)
        return 2
    catch_signals()
    wave = Wave(
        plan,
        box,
        output,
        archive=archive,
        report=report,
        revision=revision,
        inputs=inputs,
        conditions=conditions,
        quiet_wait=args.quiet_wait,
    )
    try:
        with contextlib.ExitStack() as stack:
            if len(plan.lanes) > len(lanes):
                lanes.append(stack.enter_context(second_lane(output, revision, box.release)))
            code = wave.run(lanes[: len(plan.lanes)], ROOT)
    except FAILURES as error:
        # A guest that is still leased keeps its worktree, so that it can be released.
        wave.error(str(error))
        code = wave.finish()
    if args.json:
        print(json.dumps(wave.summary, indent=2))
    else:
        print(f"{wave.summary['state']}: {output / 'wave.json'}")
    return code


if __name__ == "__main__":
    sys.exit(main())
