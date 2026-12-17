"""Opt-in standalone macOS operator-session soak harness (#183).

Runs ONLY when explicitly requested via `just verify-macos-smokes operator-soak`
(or `MACOS_QA_SUITE=operator-soak`). Never part of `run_wave.py` and never a
release or deploy gate.
"""

from __future__ import annotations

import hashlib
import json
import os
import statistics
import subprocess
import time
from collections.abc import Iterable, Sequence
from contextlib import ExitStack, suppress
from dataclasses import asdict, dataclass
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import IO, Any

from _plugin_bundle import DARWIN_ARM64
from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    SERVICE,
    environment,
    install,
    restart_service,
)
from macos_qa.appshot import rpc
from macos_qa.overlay import lines
from macos_qa.packaging import executable, service_pid
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    bring_forward,
    fixture,
    sample,
    send_command,
    stable_target,
    wait_for,
)

Payload = dict[str, Any]
KEYS = ("North", "South", "East", "West")
ESCAPE, LETTER = 53, 0
DEFAULT_SOAK_SECONDS = 1800
MIN_SOAK_SECONDS = 10
CYCLE_KINDS = (
    "full_sequence",
    "hid_interrupt_resume",
    "revise_cancel_escape",
    "read_only_compact_foreign",
)
REQUIRED_SAMPLE_KEYS = (
    "kind",
    "elapsed_seconds",
    "cycle_index",
    "cycle_kind",
    "outcome",
    "expected_presses",
    "observed_presses",
    "service_pid",
    "service",
    "taps",
    "held",
)
REQUIRED_METRIC_KEYS = (
    "pid",
    "rss_kib",
    "cpu_percent",
    "cpu_seconds",
    "fd_count",
    "thread_count",
)
FOREIGN_TOKEN = "foreign-caller-token-not-owner-00000000000000000000000000000000"


@dataclass(frozen=True)
class SoakThresholds:
    """Bounds that decide whether a soak run leaked resources or failed to return to idle."""

    max_rss_growth_kib: int = 65_536  # 64 MiB post-warmup growth
    max_fd_growth: int = 16
    max_thread_growth: int = 16
    max_idle_cpu_percent: float = 5.0
    max_warmup_samples: int = 8


DEFAULT_THRESHOLDS = SoakThresholds()


def resolve_duration_seconds(
    cli_duration: int | None = None,
    *,
    env: dict[str, str] | None = None,
    staged_file: Path | None = None,
) -> int:
    """Resolve soak duration from CLI, guest env, staged host env, or 30-min default."""
    raw: int | str | None = cli_duration
    if raw is None:
        source = os.environ if env is None else env
        raw = source.get("MACOS_QA_SOAK_SECONDS")
    if raw is None:
        path = staged_file if staged_file is not None else BUILD / "soak-seconds"
        if path.is_file():
            raw = path.read_text().strip() or None
    if raw is None:
        return DEFAULT_SOAK_SECONDS
    try:
        value = int(raw)
    except (TypeError, ValueError) as error:
        raise ValueError(f"invalid soak duration: {raw!r}") from error
    if value < MIN_SOAK_SECONDS:
        raise ValueError(f"soak duration must be at least {MIN_SOAK_SECONDS} seconds, got {value}")
    return value


def cooldown_seconds_for(duration_seconds: int) -> float:
    """Final idle cooldown window reserved at the end of a soak run."""
    return round(min(10.0, max(3.0, duration_seconds * 0.1)), 3)


def restart_interval_seconds(duration_seconds: int) -> float:
    """Mid-soak restart cadence: every 5 min on a 30m soak, ~18-20s on a 60s smoke."""
    active = max(1.0, duration_seconds - cooldown_seconds_for(duration_seconds))
    return round(min(300.0, max(18.0, active / 3.0)), 3)


def parse_cpu_time(raw: str) -> float:
    """Parse macOS `ps -o cputime=` (`MM:SS.cc`, `HH:MM:SS`, `D-HH:MM:SS`) into seconds."""
    text = raw.strip()
    if not text:
        raise ValueError("empty cputime")
    days = 0
    if "-" in text:
        day_part, text = text.split("-", 1)
        days = int(day_part)
    parts = text.split(":")
    if len(parts) == 2:
        hours = 0
        minutes = int(parts[0])
        seconds = float(parts[1])
    elif len(parts) == 3:
        hours = int(parts[0])
        minutes = int(parts[1])
        seconds = float(parts[2])
    else:
        raise ValueError(f"unrecognized cputime format: {raw!r}")
    if days < 0 or hours < 0 or minutes < 0 or seconds < 0:
        raise ValueError(f"negative cputime: {raw!r}")
    return round(days * 86400 + hours * 3600 + minutes * 60 + seconds, 4)


def parse_ps_metrics(output: str) -> tuple[int, float, float]:
    """Parse `ps -p <pid> -o rss=,%cpu=,cputime=` output into (rss_kib, cpu_pct, cpu_seconds)."""
    fields = output.strip().split()
    if len(fields) != 3:
        raise ValueError(f"unexpected ps output: {output!r}")
    rss_kib = int(fields[0])
    cpu_percent = float(fields[1])
    cpu_seconds = parse_cpu_time(fields[2])
    return rss_kib, cpu_percent, cpu_seconds


def parse_lsof_fd_count(output: str) -> int:
    """Count numeric open file descriptors from `lsof -n -P -p <pid> -F f` output."""
    return sum(
        1
        for line in output.splitlines()
        if line.startswith("f") and len(line) > 1 and line[1:].isdigit()
    )


def sample_process_metrics(pid: int) -> Payload | None:
    """Collect RSS KiB, CPU %, cumulative CPU seconds, open FD count, and thread count."""
    ps_run = subprocess.run(
        ["ps", "-p", str(pid), "-o", "rss=,%cpu=,cputime="],
        capture_output=True,
        text=True,
        timeout=5,
        check=False,
    )
    if ps_run.returncode != 0 or not ps_run.stdout.strip():
        return None
    rss_kib, cpu_percent, cpu_seconds = parse_ps_metrics(ps_run.stdout)

    threads_run = subprocess.run(
        ["ps", "-M", "-p", str(pid)],
        capture_output=True,
        text=True,
        timeout=5,
        check=False,
    )
    if threads_run.returncode != 0:
        return None
    thread_lines = [line for line in threads_run.stdout.splitlines() if line.strip()]
    thread_count = max(0, len(thread_lines) - 1)

    lsof_run = subprocess.run(
        ["lsof", "-n", "-P", "-p", str(pid), "-F", "f"],
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    if lsof_run.returncode != 0:
        return None
    fd_count = parse_lsof_fd_count(lsof_run.stdout)
    return {
        "pid": pid,
        "rss_kib": rss_kib,
        "cpu_percent": cpu_percent,
        "cpu_seconds": cpu_seconds,
        "fd_count": fd_count,
        "thread_count": thread_count,
    }


def _is_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def validate_metrics(metrics: Any, label: str) -> list[str]:
    """Validate one process telemetry block."""
    if not isinstance(metrics, dict):
        return [f"incomplete_sample: {label} metrics missing or not an object"]
    problems: list[str] = []
    for key in REQUIRED_METRIC_KEYS:
        if key not in metrics or metrics[key] is None:
            problems.append(f"incomplete_sample: {label}.{key} is missing")
            continue
        value = metrics[key]
        if key in ("pid", "rss_kib", "fd_count", "thread_count"):
            if not _is_int(value) or value <= 0:
                problems.append(f"incomplete_sample: {label}.{key} must be a positive int")
        elif not _is_number(value) or value < 0:
            problems.append(f"incomplete_sample: {label}.{key} must be a non-negative number")
    return problems


def validate_sample(row: Any, index: int) -> list[str]:
    """Check that one recorded soak sample contains every required telemetry field."""
    if not isinstance(row, dict):
        return [f"incomplete_sample: sample {index} is not an object"]
    problems: list[str] = []
    for key in REQUIRED_SAMPLE_KEYS:
        if key not in row or row[key] is None:
            problems.append(f"incomplete_sample: sample {index} missing {key}")
    if problems:
        return problems
    if row["kind"] not in ("cycle", "restart", "idle_start", "idle"):
        problems.append(f"incomplete_sample: sample {index} invalid kind {row['kind']!r}")
    if not _is_number(row["elapsed_seconds"]) or row["elapsed_seconds"] < 0:
        problems.append(f"incomplete_sample: sample {index} invalid elapsed_seconds")
    for key in ("cycle_index", "expected_presses", "observed_presses", "taps", "held"):
        if not _is_int(row[key]) or row[key] < 0:
            problems.append(f"incomplete_sample: sample {index} invalid {key}")
    if not _is_int(row["service_pid"]) or row["service_pid"] <= 0:
        problems.append(f"incomplete_sample: sample {index} invalid service_pid")
    problems.extend(validate_metrics(row["service"], f"sample[{index}].service"))
    if row.get("overlay_host") is not None:
        problems.extend(validate_metrics(row["overlay_host"], f"sample[{index}].overlay_host"))
    return problems


def select_warmup_and_steady(
    samples: Sequence[Payload], *, max_warmup: int = DEFAULT_THRESHOLDS.max_warmup_samples
) -> tuple[list[Payload], list[Payload], list[Payload]]:
    """Split an epoch's samples into (warmup, steady, steady_tail) windows.

    Warmup skips initial allocation/cache population. Steady-state tail is the
    final slice of steady samples used to detect sustained drift rather than a
    single transient spike.
    """
    items = list(samples)
    count = len(items)
    if count == 0:
        return [], [], []
    if count == 1:
        return items, [], []
    warmup_count = min(max(1, count // 4), max_warmup, count - 1)
    warmup = items[:warmup_count]
    steady = items[warmup_count:]
    tail_count = min(max(1, len(steady) // 3), max_warmup)
    tail = steady[-tail_count:]
    return warmup, steady, tail


def _median_metric(rows: Sequence[Payload], target: str, metric: str) -> float:
    return float(statistics.median(row[target][metric] for row in rows))


def _max_metric(rows: Sequence[Payload], target: str, metric: str) -> int:
    return max(int(row[target][metric]) for row in rows)


def _score_epoch(
    pid: int,
    epoch_samples: Sequence[Payload],
    thresholds: SoakThresholds,
    *,
    target: str = "service",
) -> tuple[Payload, list[str]]:
    warmup, steady, tail = select_warmup_and_steady(
        epoch_samples, max_warmup=thresholds.max_warmup_samples
    )
    warmup_stats = {
        metric: round(_median_metric(warmup, target, metric), 2)
        for metric in ("rss_kib", "fd_count", "thread_count")
    }
    if not steady:
        summary: Payload = {
            f"{target}_pid": pid,
            "cycle_count": len(epoch_samples),
            "warmup_count": len(warmup),
            "steady_count": 0,
            "warmup": warmup_stats,
            "steady_tail": warmup_stats,
            "steady_max": {
                metric: _max_metric(warmup, target, metric)
                for metric in ("rss_kib", "fd_count", "thread_count")
            },
            "deltas": {"rss_kib": 0.0, "fd_count": 0.0, "thread_count": 0.0},
        }
        return summary, []

    tail_stats = {
        metric: round(_median_metric(tail, target, metric), 2)
        for metric in ("rss_kib", "fd_count", "thread_count")
    }
    max_stats = {
        metric: _max_metric(steady, target, metric)
        for metric in ("rss_kib", "fd_count", "thread_count")
    }
    deltas = {
        metric: round(tail_stats[metric] - warmup_stats[metric], 2)
        for metric in ("rss_kib", "fd_count", "thread_count")
    }
    failures: list[str] = []
    if deltas["rss_kib"] > thresholds.max_rss_growth_kib:
        failures.append(
            f"rss_leak ({target} pid={pid}): +{deltas['rss_kib']} KiB "
            f"(limit {thresholds.max_rss_growth_kib} KiB)"
        )
    if deltas["fd_count"] > thresholds.max_fd_growth:
        failures.append(
            f"fd_leak ({target} pid={pid}): +{deltas['fd_count']} fds "
            f"(limit {thresholds.max_fd_growth})"
        )
    if deltas["thread_count"] > thresholds.max_thread_growth:
        failures.append(
            f"thread_leak ({target} pid={pid}): +{deltas['thread_count']} threads "
            f"(limit {thresholds.max_thread_growth})"
        )
    summary = {
        f"{target}_pid": pid,
        "cycle_count": len(epoch_samples),
        "warmup_count": len(warmup),
        "steady_count": len(steady),
        "warmup": warmup_stats,
        "steady_tail": tail_stats,
        "steady_max": max_stats,
        "deltas": deltas,
    }
    return summary, failures


def evaluate_soak(
    samples: Sequence[Payload],
    *,
    duration_seconds: int = DEFAULT_SOAK_SECONDS,
    thresholds: SoakThresholds = DEFAULT_THRESHOLDS,
    require_all_cycle_kinds: bool = True,
) -> Payload:
    """Pure leak-detection and invariant gate over collected soak samples."""
    failures: list[str] = []
    if not samples:
        return {
            "passed": False,
            "failures": ["incomplete_sample: no soak samples recorded"],
            "duration_seconds": duration_seconds,
            "elapsed_seconds": 0.0,
            "cycles_total": 0,
            "cycles_by_kind": {},
            "restarts": 0,
            "total_expected_presses": 0,
            "total_observed_presses": 0,
            "max_taps_after_close": 0,
            "max_held_after_close": 0,
            "thresholds": asdict(thresholds),
            "epochs": [],
            "overlay_epochs": [],
            "idle": None,
        }

    for idx, row in enumerate(samples):
        failures.extend(validate_sample(row, idx))

    if failures:
        return {
            "passed": False,
            "failures": failures,
            "duration_seconds": duration_seconds,
            "elapsed_seconds": float(samples[-1].get("elapsed_seconds") or 0.0)
            if isinstance(samples[-1], dict)
            else 0.0,
            "cycles_total": sum(
                1 for r in samples if isinstance(r, dict) and r.get("kind") == "cycle"
            ),
            "cycles_by_kind": {},
            "restarts": sum(
                1 for r in samples if isinstance(r, dict) and r.get("kind") == "restart"
            ),
            "total_expected_presses": 0,
            "total_observed_presses": 0,
            "max_taps_after_close": 0,
            "max_held_after_close": 0,
            "thresholds": asdict(thresholds),
            "epochs": [],
            "overlay_epochs": [],
            "idle": None,
        }

    cycles = [row for row in samples if row["kind"] == "cycle"]
    restarts = [row for row in samples if row["kind"] == "restart"]
    idle_starts = [row for row in samples if row["kind"] == "idle_start"]
    idles = [row for row in samples if row["kind"] == "idle"]

    if not cycles:
        failures.append("incomplete_sample: no soak cycles completed")
    if not idles or samples[-1]["kind"] != "idle":
        failures.append("failed_idle_return: missing final idle cooldown sample")

    cycles_by_kind: dict[str, int] = {}
    for row in cycles:
        kind = str(row["cycle_kind"])
        cycles_by_kind[kind] = cycles_by_kind.get(kind, 0) + 1

    if require_all_cycle_kinds:
        missing_kinds = [kind for kind in CYCLE_KINDS if cycles_by_kind.get(kind, 0) == 0]
        if missing_kinds:
            failures.append(f"incomplete_sample: missing cycle kinds {', '.join(missing_kinds)}")

    prev_expected = 0
    for idx, row in enumerate(samples):
        if row["outcome"] != "passed":
            detail = row.get("error") or row["outcome"]
            failures.append(f"phase_failed: sample {idx} ({row['cycle_kind']}) failed: {detail}")
        expected = int(row["expected_presses"])
        observed = int(row["observed_presses"])
        if observed != expected:
            failures.append(
                f"press_mismatch: sample {idx} ({row['cycle_kind']}) expected {expected}, "
                f"observed {observed}"
            )
        if expected < prev_expected:
            failures.append(
                f"press_mismatch: sample {idx} expected_presses decreased "
                f"({expected} < {prev_expected})"
            )
        prev_expected = expected
        if int(row["taps"]) != 0:
            failures.append(
                f"leaked_event_tap: sample {idx} ({row['cycle_kind']}) left taps={row['taps']}"
            )
        if int(row["held"]) != 0:
            failures.append(
                f"held_input: sample {idx} ({row['cycle_kind']}) left held={row['held']}"
            )

    if cycles and int(samples[-1]["expected_presses"]) <= 0:
        failures.append("press_mismatch: zero verified presses recorded")

    # Group contiguous cycle samples by service PID so each daemon lifetime is
    # scored against its own post-warmup baseline.
    epochs: list[tuple[int, list[Payload]]] = []
    for row in cycles:
        pid = int(row["service_pid"])
        if not epochs or epochs[-1][0] != pid:
            epochs.append((pid, [row]))
        else:
            epochs[-1][1].append(row)

    epoch_summaries: list[Payload] = []
    for pid, group in epochs:
        summary, epoch_failures = _score_epoch(pid, group, thresholds, target="service")
        epoch_summaries.append(summary)
        failures.extend(epoch_failures)

    # If sky-cua-overlay-host ran during cycles, check it for leaks too.
    overlay_groups: list[tuple[int, list[Payload]]] = []
    for row in cycles:
        overlay = row.get("overlay_host")
        if overlay is None:
            continue
        pid = int(overlay["pid"])
        if not overlay_groups or overlay_groups[-1][0] != pid:
            overlay_groups.append((pid, [row]))
        else:
            overlay_groups[-1][1].append(row)

    overlay_summaries: list[Payload] = []
    for pid, group in overlay_groups:
        summary, overlay_failures = _score_epoch(pid, group, thresholds, target="overlay_host")
        overlay_summaries.append(summary)
        failures.extend(overlay_failures)

    idle_summary: Payload | None = None
    if idles:
        idle = idles[-1]
        pre_idle = idle_starts[-1] if idle_starts else (cycles[-1] if cycles else None)
        cooldown_wall = 0.0
        cpu_delta = 0.0
        cpu_rate = float(idle["service"]["cpu_percent"])
        if pre_idle is not None and int(pre_idle["service_pid"]) == int(idle["service_pid"]):
            cooldown_wall = round(
                max(0.0, float(idle["elapsed_seconds"]) - float(pre_idle["elapsed_seconds"])), 3
            )
            cpu_delta = round(
                max(
                    0.0,
                    float(idle["service"]["cpu_seconds"])
                    - float(pre_idle["service"]["cpu_seconds"]),
                ),
                4,
            )
            if cooldown_wall > 0:
                cpu_rate = round((cpu_delta / cooldown_wall) * 100.0, 2)

        idle_deltas: dict[str, float] = {}
        matching_epoch = next(
            (e for e in reversed(epoch_summaries) if e["service_pid"] == int(idle["service_pid"])),
            None,
        )
        if matching_epoch is not None:
            for metric in ("rss_kib", "fd_count", "thread_count"):
                idle_deltas[metric] = round(
                    float(idle["service"][metric]) - float(matching_epoch["warmup"][metric]), 2
                )
            if idle_deltas["rss_kib"] > thresholds.max_rss_growth_kib:
                failures.append(
                    f"failed_idle_return: idle RSS +{idle_deltas['rss_kib']} KiB above warmup "
                    f"(limit {thresholds.max_rss_growth_kib} KiB)"
                )
            if idle_deltas["fd_count"] > thresholds.max_fd_growth:
                failures.append(
                    f"failed_idle_return: idle FDs +{idle_deltas['fd_count']} above warmup "
                    f"(limit {thresholds.max_fd_growth})"
                )
            if idle_deltas["thread_count"] > thresholds.max_thread_growth:
                failures.append(
                    f"failed_idle_return: idle threads +{idle_deltas['thread_count']} above warmup "
                    f"(limit {thresholds.max_thread_growth})"
                )

        if cpu_rate > thresholds.max_idle_cpu_percent:
            failures.append(
                f"failed_idle_return: idle CPU {cpu_rate}% exceeds limit "
                f"{thresholds.max_idle_cpu_percent}%"
            )

        idle_summary = {
            "service_pid": int(idle["service_pid"]),
            "cooldown_seconds": cooldown_wall,
            "cpu_seconds_delta": cpu_delta,
            "cpu_percent": cpu_rate,
            "taps": int(idle["taps"]),
            "held": int(idle["held"]),
            "rss_kib": int(idle["service"]["rss_kib"]),
            "fd_count": int(idle["service"]["fd_count"]),
            "thread_count": int(idle["service"]["thread_count"]),
            "deltas_from_warmup": idle_deltas,
        }

    return {
        "passed": not failures,
        "failures": failures,
        "duration_seconds": duration_seconds,
        "elapsed_seconds": round(float(samples[-1]["elapsed_seconds"]), 3),
        "cycles_total": len(cycles),
        "cycles_by_kind": cycles_by_kind,
        "restarts": len(restarts),
        "total_expected_presses": int(samples[-1]["expected_presses"]),
        "total_observed_presses": int(samples[-1]["observed_presses"]),
        "max_taps_after_close": max(int(row["taps"]) for row in samples),
        "max_held_after_close": max(int(row["held"]) for row in samples),
        "thresholds": asdict(thresholds),
        "epochs": epoch_summaries,
        "overlay_epochs": overlay_summaries,
        "idle": idle_summary,
    }


class Person:
    """Persistent `Operator person` child for real HID keys, tap count, and held-input checks."""

    def __init__(self) -> None:
        self.proc = subprocess.Popen(
            [str(BUILD / "Operator"), "person"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

    def _ask(self, verb: str, value: int) -> Payload:
        assert self.proc.stdin and self.proc.stdout
        print(f"{verb} {value}", file=self.proc.stdin, flush=True)
        line = self.proc.stdout.readline()
        if not line:
            err = self.proc.stderr.read() if self.proc.stderr else ""
            raise RuntimeError(f"Operator person exited unexpectedly: {err}")
        return json.loads(line)

    def key(self, code: int) -> int:
        return int(self._ask("key", code)["posted"])

    def taps(self, pid: int) -> int:
        return int(self._ask("taps", pid)["taps"])

    def held(self) -> int:
        return int(self._ask("held", 0)["held"])

    def close(self) -> None:
        if self.proc.stdin and not self.proc.stdin.closed:
            self.proc.stdin.close()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=5)


class ManagedDaemon:
    """Installed `sky-cua-service` daemon with clean mid-soak restart support."""

    def __init__(self, runtime: Path, endpoint: Path, env: dict[str, str], log: IO[str]) -> None:
        self.runtime = runtime
        self.endpoint = endpoint
        self.env = env
        self.log = log
        self.proc: subprocess.Popen[str] | None = None

    @property
    def pid(self) -> int:
        assert self.proc is not None
        return self.proc.pid

    def start(self) -> int:
        assert self.proc is None
        self.proc = subprocess.Popen(
            [str(SERVICE), "daemon"],
            cwd=self.runtime,
            env=self.env,
            stdout=self.log,
            stderr=subprocess.STDOUT,
            text=True,
        )
        wait_for(self.endpoint.is_socket, "installed service socket", 15)
        peer = service_pid(self.endpoint)
        assert peer == self.proc.pid and executable(peer) == SERVICE, (peer, self.proc.pid)
        health = rpc(self.endpoint, "health")
        assert health.get("ok") is True, health
        caps = set(health.get("capabilities") or ())
        assert {"mac.operator_session.v1", "mac.compact_map.v1"} <= caps, caps
        cli_health = json.loads(
            subprocess.check_output(
                [str(LAUNCHER), "health"],
                cwd=self.runtime,
                env=self.env,
                text=True,
                timeout=15,
            )
        )
        assert cli_health.get("ok") is True and cli_health.get("service_socket") == str(
            self.endpoint
        ), cli_health
        return peer

    def stop(self, *, timeout: float = 12.0) -> None:
        if self.proc is None:
            return
        proc, self.proc = self.proc, None
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired as exc:
                proc.kill()
                proc.wait(timeout=5)
                raise RuntimeError(
                    f"service {proc.pid} did not exit within {timeout}s of SIGTERM"
                ) from exc
            wait_for(lambda: not self.endpoint.exists(), "service socket release", 5)

    def restart(self) -> tuple[int, int]:
        old_pid = self.pid
        self.stop()
        new_pid = self.start()
        assert new_pid != old_pid
        return old_pid, new_pid

    def overlay_host_pid(self) -> int | None:
        sock = self.endpoint.with_name("agent-cursor.sock")
        if not sock.is_socket():
            return None
        try:
            return service_pid(sock)
        except OSError:
            return None


class OperatorHarness:
    """Runs operator-session operations via installed `sky-cua-client` and socket RPC."""

    def __init__(
        self,
        runtime: Path,
        endpoint: Path,
        env: dict[str, str],
        window: Payload,
        log_path: Path,
        person: Person,
    ) -> None:
        self.runtime = runtime
        self.endpoint = endpoint
        self.env = env
        self.window = window
        self.log_path = log_path
        self.person = person
        self.turn_counter = 0
        self.expected_presses: list[str] = []
        self._press_log_offset = 0
        self._observed_presses: list[Payload] = []
        self.active_session: tuple[str, str] | None = None

    def _turn(self, label: str) -> str:
        self.turn_counter += 1
        return f"soak-{self.turn_counter}-{label}"

    def cli(self, *args: str, expect_error: bool = False) -> Payload:
        run = subprocess.run(
            [str(LAUNCHER), *args],
            cwd=self.runtime,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )
        if not run.stdout.strip():
            raise AssertionError(
                f"sky-cua-client exited {run.returncode} with empty stdout: {run.stderr}"
            )
        payload: Payload = json.loads(run.stdout)
        if expect_error:
            assert run.returncode != 0, payload
        else:
            assert run.returncode == 0, (run.returncode, payload, run.stderr)
        return payload

    def socket_op(self, label: str, action: Payload) -> Payload:
        return rpc(
            self.endpoint,
            "mac_operator_session",
            context={"session_id": "soak-socket", "turn_id": self._turn(label)},
            action=action,
        )

    def open_session(self, *, mode: str = "full") -> Payload:
        reply = self.cli(
            "mac-operator-session",
            "open",
            "--context-session-id",
            "soak-cli",
            "--turn-id",
            self._turn(f"open-{mode}"),
            "--pid",
            str(self.window["pid"]),
            "--window-id",
            str(self.window["window_id"]),
            "--mode",
            mode,
            "--ttl-ms",
            "60000",
            "--wait-ms",
            "3000",
            "--include-controls",
        )
        result = reply["result"]
        assert result["mode"] == mode, result
        assert result["session_id"] and result.get("caller_token"), result
        self.active_session = (result["session_id"], result["caller_token"])
        if result["phase"] == "closed":
            raise RuntimeError(
                f"operator session {result['session_id']} closed during open: {result}"
            )
        if result["phase"] != "ready":
            result = self.wait_phase(
                result["session_id"],
                result["caller_token"],
                target_phases=("ready",),
                after_seq=result["last_seq"],
                include_controls=True,
            )[0]
        assert result["phase"] == "ready" and result.get("snapshot_id"), result
        return result

    def wait_phase(
        self,
        session_id: str,
        caller_token: str,
        *,
        target_phases: tuple[str, ...],
        after_seq: int,
        include_controls: bool = False,
        timeout: float = 8.0,
    ) -> tuple[Payload, list[Payload]]:
        deadline = time.monotonic() + timeout
        cursor = after_seq
        collected: list[Payload] = []
        last_result: Payload | None = None
        while time.monotonic() < deadline:
            flag = "--include-controls" if include_controls else "--no-controls"
            reply = self.cli(
                "mac-operator-session",
                "poll",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("poll"),
                "--session-id",
                session_id,
                "--caller-token",
                caller_token,
                "--after-seq",
                str(cursor),
                "--wait-ms",
                "1000",
                flag,
            )
            result = reply["result"]
            last_result = result
            collected.extend(result.get("events") or ())
            cursor = max(cursor, int(result["last_seq"]))
            if result["phase"] in target_phases:
                return result, collected
            if result["phase"] == "closed":
                raise RuntimeError(
                    f"operator session {session_id} closed before reaching {target_phases}; "
                    f"last={last_result}; events={collected}"
                )
        raise TimeoutError(
            f"operator session {session_id} did not reach {target_phases}; last={last_result}"
        )

    def close_session(self, session_id: str, caller_token: str) -> Payload:
        reply = self.cli(
            "mac-operator-session",
            "close",
            "--context-session-id",
            "soak-cli",
            "--turn-id",
            self._turn("close"),
            "--session-id",
            session_id,
            "--caller-token",
            caller_token,
        )
        result = reply["result"]
        assert result["phase"] == "closed", result
        if self.active_session and self.active_session[0] == session_id:
            self.active_session = None
        return result

    def close_active_if_open(self) -> None:
        if self.active_session is None:
            return
        sid, token = self.active_session
        self.active_session = None
        with suppress(OSError, ValueError):
            self.socket_op(
                "cleanup-close", {"op": "close", "session_id": sid, "caller_token": token}
            )

    def button_indices(self, controls: Payload | None) -> dict[str, int]:
        assert isinstance(controls, dict), controls
        found = {
            str(item["name"]): int(item["element_index"])
            for item in controls.get("controls") or ()
            if item.get("role") == "button" and item.get("name") in KEYS
        }
        assert set(found) == set(KEYS), (found, controls)
        return found

    def sequence_command(
        self,
        cmd_id: int,
        basis: Payload,
        snapshot_id: str,
        buttons: dict[str, int],
        keys: Sequence[str] = KEYS,
    ) -> Payload:
        base = len(self.expected_presses)
        return {
            "id": cmd_id,
            "basis": basis,
            "plan": {
                "kind": "sequence",
                "window": self.window,
                "snapshot_id": snapshot_id,
                "deadline_unix_ms": int(time.time() * 1000) + 4000,
                "background_only": False,
                "reversible_presses": list(keys),
                "steps": [
                    {
                        "id": i + 1,
                        "element_index": buttons[key],
                        "effect": {
                            "kind": "window_title",
                            "expected": f"Operator {base + i + 1} {key}",
                        },
                    }
                    for i, key in enumerate(keys)
                ],
            },
        }

    def press_command(
        self,
        cmd_id: int,
        basis: Payload,
        snapshot_id: str,
        buttons: dict[str, int],
        key: str = "North",
    ) -> Payload:
        base = len(self.expected_presses)
        return {
            "id": cmd_id,
            "basis": basis,
            "plan": {
                "kind": "press",
                "window": self.window,
                "snapshot_id": snapshot_id,
                "step": {
                    "id": 1,
                    "element_index": buttons[key],
                    "effect": {
                        "kind": "window_title",
                        "expected": f"Operator {base + 1} {key}",
                    },
                },
            },
        }

    def observed_presses(self) -> list[Payload]:
        if not self.log_path.exists():
            return list(self._observed_presses)
        size = self.log_path.stat().st_size
        if size < self._press_log_offset:
            self._press_log_offset = 0
            self._observed_presses.clear()
        with self.log_path.open("rb") as fh:
            fh.seek(self._press_log_offset)
            while True:
                raw = fh.readline()
                if not raw:
                    break
                if not raw.endswith(b"\n"):
                    break
                self._press_log_offset = fh.tell()
                text = raw.decode("utf-8").strip()
                if not text:
                    continue
                row = json.loads(text)
                if isinstance(row, dict) and row.get("event") == "press":
                    self._observed_presses.append(row)
        return list(self._observed_presses)

    def verify_press_ledger(self) -> int:
        presses = self.observed_presses()
        window_num = int(self.window["window_id"])
        actual = [(int(p["n"]), str(p["key"]), int(p["window"])) for p in presses]
        expected = [(i, key, window_num) for i, key in enumerate(self.expected_presses, start=1)]
        assert actual == expected, (
            f"Operator.log press mismatch: len(actual)={len(actual)}, len(expected)={len(expected)}, "
            f"tail_actual={actual[-6:]}, tail_expected={expected[-6:]}"
        )
        return len(presses)

    def assert_foreign_refused(self, session_id: str) -> None:
        err = self.cli(
            "mac-operator-session",
            "poll",
            "--context-session-id",
            "soak-foreign",
            "--turn-id",
            self._turn("foreign"),
            "--session-id",
            session_id,
            "--caller-token",
            FOREIGN_TOKEN,
            "--no-controls",
            expect_error=True,
        )
        assert err.get("code") == "SKY_CUA_OPERATOR_FOREIGN", err

    def assert_disarmed(self, daemon_pid: int) -> tuple[int, int]:
        wait_for(lambda: self.person.taps(daemon_pid) == 0, "event tap disarm", 4)
        taps = self.person.taps(daemon_pid)
        held = self.person.held()
        assert taps == 0, f"expected 0 taps after close/stop, got {taps}"
        assert held == 0, f"expected 0 held inputs, got {held}"
        return taps, held

    def run_full_sequence(self, daemon_pid: int) -> None:
        opened = self.open_session(mode="full")
        sid, token = opened["session_id"], opened["caller_token"]
        try:
            assert self.person.taps(daemon_pid) == 1
            self.assert_foreign_refused(sid)
            buttons = self.button_indices(opened["controls"])
            cmd = self.sequence_command(1, opened["basis"], opened["snapshot_id"], buttons, KEYS)
            reply = self.cli(
                "mac-operator-session",
                "propose",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("propose-seq"),
                "--session-id",
                sid,
                "--caller-token",
                token,
                "--command-json",
                json.dumps(cmd),
                "--wait-ms",
                "4500",
                "--no-controls",
            )
            propose = reply["result"]["propose"]
            assert propose["status"] == "verified", propose
            assert [step["id"] for step in propose["verified"]] == [1, 2, 3, 4], propose
            assert propose["skipped"] == [], propose
            self.expected_presses.extend(KEYS)
            self.verify_press_ledger()
        finally:
            self.close_session(sid, token)
        self.assert_disarmed(daemon_pid)

    def run_hid_interrupt_resume(self, daemon_pid: int) -> None:
        opened = self.open_session(mode="full")
        sid, token = opened["session_id"], opened["caller_token"]
        try:
            assert self.person.taps(daemon_pid) == 1
            stale_basis = opened["basis"]
            stale_snapshot = opened["snapshot_id"]
            stale_buttons = self.button_indices(opened["controls"])
            seq = int(opened["last_seq"])

            self.person.key(LETTER)
            paused, events = self.wait_phase(
                sid, token, target_phases=("paused",), after_seq=seq, include_controls=False
            )
            assert any(
                ev["event"].get("type") == "paused" and ev["event"].get("reason") == "activity"
                for ev in events
            ), events
            assert paused["phase"] == "paused", paused

            resumed_reply = self.cli(
                "mac-operator-session",
                "resume",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("resume"),
                "--session-id",
                sid,
                "--caller-token",
                token,
                "--settle-ms",
                "300",
                "--wait-ms",
                "3000",
                "--include-controls",
            )
            resumed = resumed_reply["result"]
            if resumed["phase"] == "closed":
                raise RuntimeError(f"operator session {sid} closed during resume: {resumed}")
            if resumed["phase"] != "ready":
                resumed = self.wait_phase(
                    sid,
                    token,
                    target_phases=("ready",),
                    after_seq=resumed["last_seq"],
                    include_controls=True,
                )[0]
            assert resumed["basis"] != stale_basis, (resumed["basis"], stale_basis)

            stale_cmd = self.press_command(1, stale_basis, stale_snapshot, stale_buttons, "North")
            stale_reply = self.cli(
                "mac-operator-session",
                "propose",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("propose-stale"),
                "--session-id",
                sid,
                "--caller-token",
                token,
                "--command-json",
                json.dumps(stale_cmd),
                "--wait-ms",
                "2000",
                "--no-controls",
            )
            stale_outcome = stale_reply["result"]["propose"]
            assert stale_outcome["status"] == "refused", stale_outcome
            assert stale_outcome["refusal"] == "stale", stale_outcome
            self.verify_press_ledger()

            fresh_buttons = self.button_indices(resumed["controls"])
            fresh_cmd = self.press_command(
                2, resumed["basis"], resumed["snapshot_id"], fresh_buttons, "North"
            )
            fresh_reply = self.cli(
                "mac-operator-session",
                "propose",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("propose-resumed"),
                "--session-id",
                sid,
                "--caller-token",
                token,
                "--command-json",
                json.dumps(fresh_cmd),
                "--wait-ms",
                "3000",
                "--no-controls",
            )
            fresh_outcome = fresh_reply["result"]["propose"]
            assert fresh_outcome["status"] == "verified", fresh_outcome
            assert [step["id"] for step in fresh_outcome["verified"]] == [1], fresh_outcome
            self.expected_presses.append("North")
            self.verify_press_ledger()
        finally:
            self.close_session(sid, token)
        self.assert_disarmed(daemon_pid)

    def run_revise_cancel_escape(self, daemon_pid: int) -> None:
        opened = self.open_session(mode="full")
        sid, token = opened["session_id"], opened["caller_token"]
        escaped = False
        try:
            assert self.person.taps(daemon_pid) == 1
            basis_before = opened["basis"]
            snapshot_id = opened["snapshot_id"]
            buttons = self.button_indices(opened["controls"])

            # 1. Revise increments intent without discarding the ready observation.
            revised = self.cli(
                "mac-operator-session",
                "revise",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("revise"),
                "--session-id",
                sid,
                "--caller-token",
                token,
            )["result"]
            assert revised["basis"]["intent"] == basis_before["intent"] + 1, revised
            assert any(
                ev["event"].get("type") == "revision" and ev["event"].get("cause") == "intent"
                for ev in revised["events"]
            ), revised

            stale_cmd = self.press_command(1, basis_before, snapshot_id, buttons, "North")
            stale_outcome = self.socket_op(
                "revise-stale",
                {
                    "op": "propose",
                    "session_id": sid,
                    "caller_token": token,
                    "command": stale_cmd,
                    "wait_ms": 1500,
                    "include_controls": False,
                },
            )["result"]["propose"]
            assert stale_outcome["status"] == "refused" and stale_outcome["refusal"] == "stale", (
                stale_outcome
            )
            self.verify_press_ledger()

            # 2. Mid-sequence cancel while Operator.app holds the third press's AX read.
            gate = CONTROL / "gate"
            resume_file = CONTROL / "resume"
            gate.unlink(missing_ok=True)
            resume_file.unlink(missing_ok=True)
            marker = CONTROL / "Operator"
            send_command(marker, "hold")
            wait_for(lambda: not marker.exists(), "Operator accepted hold", 3)

            seq_before = int(revised["last_seq"])
            seq_cmd = self.sequence_command(2, revised["basis"], snapshot_id, buttons, KEYS)
            try:
                admit = self.socket_op(
                    "propose-hold",
                    {
                        "op": "propose",
                        "session_id": sid,
                        "caller_token": token,
                        "command": seq_cmd,
                        "wait_ms": 0,
                        "include_controls": False,
                    },
                )["result"]
                assert admit["propose"]["status"] == "admitted", admit
                wait_for(gate.exists, "Operator hold gate before press 3", 5)
                self.socket_op(
                    "cancel-mid-seq",
                    {
                        "op": "cancel",
                        "session_id": sid,
                        "caller_token": token,
                        "command_id": 2,
                    },
                )
            finally:
                resume_file.touch()

            after_cancel, cancel_events = self.wait_phase(
                sid,
                token,
                target_phases=("ready", "closed"),
                after_seq=seq_before,
                include_controls=False,
            )
            cancelled = next(
                (
                    ev["event"]
                    for ev in cancel_events
                    if ev["event"].get("type") == "cancelled" and ev["event"].get("command") == 2
                ),
                None,
            )
            assert cancelled is not None, cancel_events
            assert cancelled["reason"] == "requested", cancelled
            verified_ids = list(cancelled["verified"])
            skipped_ids = list(cancelled["skipped"])
            # Cancel triggers between_steps: step 3 finishes while held on the
            # gate and step 4 is skipped (or steps 3-4 skipped if cancelled earlier).
            assert len(verified_ids) in (2, 3), cancelled
            assert verified_ids == list(range(1, len(verified_ids) + 1)), cancelled
            assert skipped_ids == list(range(len(verified_ids) + 1, len(KEYS) + 1)), cancelled
            assert after_cancel["phase"] == "ready", after_cancel
            self.expected_presses.extend(KEYS[: len(verified_ids)])
            self.verify_press_ledger()

            # 3. Real Escape key closes the session and disarms the event tap.
            seq_before_esc = int(after_cancel["last_seq"])
            self.person.key(ESCAPE)
            closed, esc_events = self.wait_phase(
                sid,
                token,
                target_phases=("closed",),
                after_seq=seq_before_esc,
                include_controls=False,
            )
            assert closed["phase"] == "closed", closed
            assert any(
                ev["event"].get("type") == "closed" and ev["event"].get("reason") == "escape"
                for ev in esc_events
            ), esc_events
            escaped = True
            self.active_session = None
        finally:
            (CONTROL / "resume").unlink(missing_ok=True)
            (CONTROL / "gate").unlink(missing_ok=True)
            if not escaped:
                self.close_session(sid, token)
        self.assert_disarmed(daemon_pid)

    def run_read_only_compact_foreign(self, daemon_pid: int) -> None:
        opened = self.open_session(mode="read_only")
        sid, token = opened["session_id"], opened["caller_token"]
        try:
            assert self.person.taps(daemon_pid) == 0
            buttons = self.button_indices(opened["controls"])
            polled = self.cli(
                "mac-operator-session",
                "poll",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("ro-poll"),
                "--session-id",
                sid,
                "--caller-token",
                token,
                "--after-seq",
                "0",
                "--wait-ms",
                "0",
                "--include-controls",
            )["result"]
            assert polled["mode"] == "read_only" and polled["phase"] == "ready", polled
            self.button_indices(polled["controls"])

            cmd = self.press_command(1, opened["basis"], opened["snapshot_id"], buttons, "North")
            propose = self.cli(
                "mac-operator-session",
                "propose",
                "--context-session-id",
                "soak-cli",
                "--turn-id",
                self._turn("ro-propose"),
                "--session-id",
                sid,
                "--caller-token",
                token,
                "--command-json",
                json.dumps(cmd),
                "--wait-ms",
                "1000",
                "--no-controls",
            )["result"]["propose"]
            assert propose["status"] == "refused" and propose["refusal"] == "no_grant", propose
            self.assert_foreign_refused(sid)
        finally:
            self.close_session(sid, token)

        compact = rpc(
            self.endpoint,
            "mac_compact_map",
            context={"session_id": "soak-compact", "turn_id": self._turn("compact-map")},
            target=self.window,
            frontmost=False,
            options={"max_elements": 64},
        )
        assert compact["type"] == "mac_compact_map", compact
        assert compact["window"] == self.window, compact
        update = compact["update"]
        assert update["authority"] == "read_only_context", update
        labels = {
            str(ctrl.get("label"))
            for ctrl in update.get("controls") or ()
            if ctrl.get("role") == "button"
        }
        assert set(KEYS) <= labels, (labels, update)
        self.verify_press_ledger()
        self.assert_disarmed(daemon_pid)


def _record_sample(
    samples_path: Path,
    samples: list[Payload],
    *,
    kind: str,
    started: float,
    cycle_index: int,
    cycle_kind: str,
    outcome: str,
    error: str | None,
    expected_presses: int,
    observed_presses: int,
    daemon: ManagedDaemon,
    person: Person,
) -> Payload:
    svc_pid = daemon.proc.pid if daemon.proc is not None else None
    svc_metrics = sample_process_metrics(svc_pid) if svc_pid is not None else None
    overlay_pid = daemon.overlay_host_pid()
    overlay_metrics = sample_process_metrics(overlay_pid) if overlay_pid else None
    taps = person.taps(svc_pid) if svc_pid is not None else 0
    held = person.held()
    row: Payload = {
        "kind": kind,
        "elapsed_seconds": round(time.monotonic() - started, 3),
        "cycle_index": cycle_index,
        "cycle_kind": cycle_kind,
        "outcome": outcome,
        "error": error,
        "expected_presses": expected_presses,
        "observed_presses": observed_presses,
        "service_pid": svc_pid,
        "service": svc_metrics,
        "overlay_host": overlay_metrics,
        "taps": taps,
        "held": held,
    }
    samples.append(row)
    with samples_path.open("a") as out:
        out.write(json.dumps(row) + "\n")
        out.flush()
    return row


def _verify_installed_binaries() -> None:
    manifest = json.loads((INSTALL / "RELEASE.json").read_bytes())
    client_bin = INSTALL / "bin/runtimes" / DARWIN_ARM64 / "sky-cua-client"
    for binary in (SERVICE, client_bin):
        relative = str(binary.relative_to(INSTALL))
        assert hashlib.sha256(binary.read_bytes()).hexdigest() == manifest["sha256"][relative], (
            f"installed binary checksum mismatch: {relative}"
        )


def _iter_cycle_kinds() -> Iterable[str]:
    while True:
        yield from CYCLE_KINDS


def run_operator_soak(duration_seconds: int = DEFAULT_SOAK_SECONDS) -> Payload:
    """Run the intense opt-in macOS operator soak against the installed archive."""
    if duration_seconds < MIN_SOAK_SECONDS:
        raise ValueError(
            f"soak duration must be at least {MIN_SOAK_SECONDS} seconds, got {duration_seconds}"
        )
    install()
    restart_service()
    _verify_installed_binaries()

    cooldown = cooldown_seconds_for(duration_seconds)
    restart_cadence = restart_interval_seconds(duration_seconds)
    active_budget = max(1.0, duration_seconds - cooldown)

    samples_path = EVIDENCE / "soak-samples.jsonl"
    summary_path = EVIDENCE / "soak-summary.json"
    operator_log = EVIDENCE / "Operator.log"
    samples: list[Payload] = []

    with ExitStack() as stack:
        runtime = Path(stack.enter_context(TemporaryDirectory(dir="/tmp")))
        endpoint = runtime / "service.sock"
        env = dict(
            environment(),
            XDG_RUNTIME_DIR=str(runtime),
            TMPDIR=str(runtime),
            SKY_CUA_SERVICE_SOCKET_PATH=str(endpoint),
        )
        daemon_log = stack.enter_context((EVIDENCE / "soak-daemon.log").open("a"))
        daemon = ManagedDaemon(runtime, endpoint, env, daemon_log)
        stack.callback(daemon.stop)
        daemon.start()

        pid = stack.enter_context(fixture("Operator", binary="Operator"))
        bring_forward("Operator", pid)
        wait_for(lambda: bool(lines(operator_log)), "Operator window log", 5)
        window_id = int(lines(operator_log)[0]["window"])
        bounds = next(w["bounds"] for w in sample()["windows"] if w["id"] == window_id)
        x = bounds["X"] + bounds["Width"] / 2
        y = bounds["Y"] + bounds["Height"] / 2
        stable_target(pid, x, y)

        person = Person()
        stack.callback(person.close)
        window = {"pid": pid, "window_id": str(window_id)}
        harness = OperatorHarness(runtime, endpoint, env, window, operator_log, person)
        stack.callback(harness.close_active_if_open)

        started = time.monotonic()
        last_restart = started
        restart_count = 0
        cycle_index = 0
        kinds = iter(_iter_cycle_kinds())
        round_complete = False
        just_restarted = False
        aborted = False

        runners = {
            "full_sequence": harness.run_full_sequence,
            "hid_interrupt_resume": harness.run_hid_interrupt_resume,
            "revise_cancel_escape": harness.run_revise_cancel_escape,
            "read_only_compact_foreign": harness.run_read_only_compact_foreign,
        }

        try:
            while True:
                elapsed = time.monotonic() - started
                if round_complete and not just_restarted and elapsed >= active_budget:
                    break
                cycle_kind = next(kinds)
                cycle_index += 1
                just_restarted = False
                outcome = "passed"
                error_text: str | None = None
                try:
                    runners[cycle_kind](daemon.pid)
                except Exception as error:
                    outcome = "failed"
                    error_text = f"{type(error).__name__}: {error}"
                    harness.close_active_if_open()
                observed = len(harness.observed_presses())
                row = _record_sample(
                    samples_path,
                    samples,
                    kind="cycle",
                    started=started,
                    cycle_index=cycle_index,
                    cycle_kind=cycle_kind,
                    outcome=outcome,
                    error=error_text,
                    expected_presses=len(harness.expected_presses),
                    observed_presses=observed,
                    daemon=daemon,
                    person=person,
                )
                print(
                    f"soak cycle={cycle_index} kind={cycle_kind} outcome={outcome} "
                    f"presses={observed}/{len(harness.expected_presses)} "
                    f"rss={row['service']['rss_kib'] if row['service'] else None}KiB "
                    f"fds={row['service']['fd_count'] if row['service'] else None} "
                    f"taps={row['taps']} held={row['held']} t={row['elapsed_seconds']}s",
                    flush=True,
                )
                if outcome != "passed":
                    aborted = True
                    break

                if cycle_index % len(CYCLE_KINDS) == 0:
                    round_complete = True
                    now_ts = time.monotonic()
                    remaining = active_budget - (now_ts - started)
                    due_restart = (now_ts - last_restart) >= restart_cadence
                    need_first_restart = (
                        restart_count == 0
                        and duration_seconds >= 20
                        and remaining <= restart_cadence
                    )
                    if (due_restart or need_first_restart) and remaining > 3.0:
                        restart_outcome = "passed"
                        restart_err: str | None = None
                        try:
                            harness.assert_disarmed(daemon.pid)
                            daemon.restart()
                            restart_count += 1
                            last_restart = time.monotonic()
                            just_restarted = True
                        except Exception as error:
                            restart_outcome = "failed"
                            restart_err = f"{type(error).__name__}: {error}"
                        _record_sample(
                            samples_path,
                            samples,
                            kind="restart",
                            started=started,
                            cycle_index=cycle_index,
                            cycle_kind="service_restart",
                            outcome=restart_outcome,
                            error=restart_err,
                            expected_presses=len(harness.expected_presses),
                            observed_presses=len(harness.observed_presses()),
                            daemon=daemon,
                            person=person,
                        )
                        if restart_outcome != "passed":
                            aborted = True
                            break
        finally:
            harness.close_active_if_open()
            if not aborted and daemon.proc is not None and daemon.proc.poll() is None:
                _record_sample(
                    samples_path,
                    samples,
                    kind="idle_start",
                    started=started,
                    cycle_index=cycle_index,
                    cycle_kind="idle_cooldown_start",
                    outcome="passed",
                    error=None,
                    expected_presses=len(harness.expected_presses),
                    observed_presses=len(harness.observed_presses()),
                    daemon=daemon,
                    person=person,
                )
                time.sleep(cooldown)
                _record_sample(
                    samples_path,
                    samples,
                    kind="idle",
                    started=started,
                    cycle_index=cycle_index,
                    cycle_kind="idle_cooldown",
                    outcome="passed",
                    error=None,
                    expected_presses=len(harness.expected_presses),
                    observed_presses=len(harness.observed_presses()),
                    daemon=daemon,
                    person=person,
                )
            summary = evaluate_soak(samples, duration_seconds=duration_seconds)
            summary_path.write_text(json.dumps(summary, indent=2) + "\n")
            print("soak summary", json.dumps(summary), flush=True)

    assert summary["passed"], f"operator-soak failed: {summary['failures']}"
    return summary
