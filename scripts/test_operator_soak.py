"""Headless unit tests for operator-soak duration config, telemetry parsing, and leak scoring."""

from __future__ import annotations

import subprocess
import sys
from copy import deepcopy
from pathlib import Path
from typing import Any

import pytest

from macos_qa import operator_soak as soak


def _metrics(
    *,
    pid: int = 1000,
    rss_kib: int = 32_000,
    cpu_percent: float = 1.0,
    cpu_seconds: float = 1.0,
    fd_count: int = 24,
    thread_count: int = 8,
) -> dict[str, Any]:
    return {
        "pid": pid,
        "rss_kib": rss_kib,
        "cpu_percent": cpu_percent,
        "cpu_seconds": cpu_seconds,
        "fd_count": fd_count,
        "thread_count": thread_count,
    }


def _sample(
    *,
    kind: str = "cycle",
    elapsed_seconds: float = 1.0,
    cycle_index: int = 1,
    cycle_kind: str = "full_sequence",
    outcome: str = "passed",
    error: str | None = None,
    expected_presses: int = 4,
    observed_presses: int | None = None,
    service_pid: int = 1000,
    service: dict[str, Any] | None = None,
    overlay_host: dict[str, Any] | None = None,
    taps: int = 0,
    held: int = 0,
) -> dict[str, Any]:
    return {
        "kind": kind,
        "elapsed_seconds": elapsed_seconds,
        "cycle_index": cycle_index,
        "cycle_kind": cycle_kind,
        "outcome": outcome,
        "error": error,
        "expected_presses": expected_presses,
        "observed_presses": expected_presses if observed_presses is None else observed_presses,
        "service_pid": service_pid,
        "service": service if service is not None else _metrics(pid=service_pid),
        "overlay_host": overlay_host,
        "taps": taps,
        "held": held,
    }


def _healthy_run(
    rounds: int = 3,
    *,
    with_restart: bool = True,
    with_overlay: bool = False,
) -> list[dict[str, Any]]:
    samples: list[dict[str, Any]] = []
    presses = 0
    elapsed = 0.0
    cpu = 0.5
    pid = 1000
    cycle_index = 0
    press_delta = {
        "full_sequence": 4,
        "hid_interrupt_resume": 1,
        "revise_cancel_escape": 3,
        "read_only_compact_foreign": 0,
    }
    for round_idx in range(rounds):
        for kind in soak.CYCLE_KINDS:
            cycle_index += 1
            elapsed += 1.5
            cpu += 0.12
            presses += press_delta[kind]
            rss = 32_000 + min(cycle_index, 3) * 1024  # small allocator warmup then flat
            overlay = (
                _metrics(pid=2000, rss_kib=14_000, fd_count=12, thread_count=4)
                if with_overlay
                else None
            )
            samples.append(
                _sample(
                    elapsed_seconds=round(elapsed, 3),
                    cycle_index=cycle_index,
                    cycle_kind=kind,
                    expected_presses=presses,
                    service_pid=pid,
                    service=_metrics(
                        pid=pid,
                        rss_kib=rss,
                        cpu_percent=4.0,
                        cpu_seconds=round(cpu, 4),
                        fd_count=24 + (cycle_index % 2),
                        thread_count=8 + (cycle_index % 2),
                    ),
                    overlay_host=overlay,
                )
            )
        if with_restart and round_idx == 0 and rounds > 1:
            elapsed += 1.0
            pid = 1001
            cpu = 0.2
            samples.append(
                _sample(
                    kind="restart",
                    elapsed_seconds=round(elapsed, 3),
                    cycle_index=cycle_index,
                    cycle_kind="service_restart",
                    expected_presses=presses,
                    service_pid=pid,
                    service=_metrics(pid=pid, rss_kib=30_000, cpu_percent=1.0, cpu_seconds=cpu),
                )
            )
    elapsed += 0.2
    samples.append(
        _sample(
            kind="idle_start",
            elapsed_seconds=round(elapsed, 3),
            cycle_index=cycle_index,
            cycle_kind="idle_cooldown_start",
            expected_presses=presses,
            service_pid=pid,
            service=_metrics(pid=pid, rss_kib=35_000, cpu_percent=3.0, cpu_seconds=round(cpu, 4)),
        )
    )
    elapsed += 6.0
    cpu += 0.02  # 0.33% CPU during 6s idle cooldown
    samples.append(
        _sample(
            kind="idle",
            elapsed_seconds=round(elapsed, 3),
            cycle_index=cycle_index,
            cycle_kind="idle_cooldown",
            expected_presses=presses,
            service_pid=pid,
            service=_metrics(pid=pid, rss_kib=35_000, cpu_percent=0.3, cpu_seconds=round(cpu, 4)),
        )
    )
    return samples


def test_resolve_duration_precedence_and_bounds(tmp_path: Path) -> None:
    staged = tmp_path / "soak-seconds"
    assert soak.resolve_duration_seconds(None, env={}, staged_file=staged) == 1800
    staged.write_text("45\n")
    assert soak.resolve_duration_seconds(None, env={}, staged_file=staged) == 45
    assert (
        soak.resolve_duration_seconds(None, env={"MACOS_QA_SOAK_SECONDS": "90"}, staged_file=staged)
        == 90
    )
    assert (
        soak.resolve_duration_seconds(60, env={"MACOS_QA_SOAK_SECONDS": "90"}, staged_file=staged)
        == 60
    )
    for bad in (0, -5, 9):
        with pytest.raises(ValueError, match="at least 10"):
            soak.resolve_duration_seconds(bad, env={}, staged_file=staged)
    with pytest.raises(ValueError, match="invalid soak duration"):
        soak.resolve_duration_seconds(
            None, env={"MACOS_QA_SOAK_SECONDS": "fast"}, staged_file=staged
        )


def test_cadence_helpers_cover_short_smoke_and_30m_soak() -> None:
    assert soak.cooldown_seconds_for(10) == 3.0
    assert soak.cooldown_seconds_for(60) == 6.0
    assert soak.cooldown_seconds_for(1800) == 10.0
    assert 18.0 <= soak.restart_interval_seconds(60) <= 20.0
    assert soak.restart_interval_seconds(1800) == 300.0


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("0:00.01", 0.01),
        ("1:23.45", 83.45),
        ("12:34.56", 754.56),
        ("1:02:03", 3723.0),
        ("1-02:03:04", 93784.0),
    ],
)
def test_parse_cpu_time_and_process_parsers(raw: str, expected: float) -> None:
    assert soak.parse_cpu_time(raw) == expected
    assert soak.parse_ps_metrics(f"  40960   1.5   {raw} \n") == (40960, 1.5, expected)
    lsof = "p1234\nfcwd\nftxt\nf0\nf1\nf2\nf9\nf10\n"
    assert soak.parse_lsof_fd_count(lsof) == 5


def test_parse_cpu_time_and_ps_reject_malformed() -> None:
    for bad in ("", "123", "1:2:3:4", "-1:00"):
        with pytest.raises(ValueError):
            soak.parse_cpu_time(bad)
    with pytest.raises(ValueError):
        soak.parse_ps_metrics("40960 1.5")


def test_select_warmup_and_steady_splits_cleanly() -> None:
    assert soak.select_warmup_and_steady([]) == ([], [], [])
    w1, s1, t1 = soak.select_warmup_and_steady([{"i": 0}])
    assert len(w1) == 1 and s1 == [] and t1 == []
    w4, s4, t4 = soak.select_warmup_and_steady([{"i": i} for i in range(4)])
    assert len(w4) == 1 and len(s4) == 3 and len(t4) == 1
    w40, s40, t40 = soak.select_warmup_and_steady([{"i": i} for i in range(40)], max_warmup=6)
    assert len(w40) == 6 and len(s40) == 34 and len(t40) == 6
    assert t40[-1]["i"] == 39


def test_evaluate_soak_passes_healthy_multi_epoch_run() -> None:
    samples = _healthy_run(rounds=3, with_restart=True, with_overlay=True)
    summary = soak.evaluate_soak(samples, duration_seconds=60)
    assert summary["passed"] is True, summary["failures"]
    assert summary["failures"] == []
    assert summary["cycles_total"] == 12
    assert summary["restarts"] == 1
    assert summary["total_expected_presses"] == summary["total_observed_presses"] == 24
    assert summary["max_taps_after_close"] == 0
    assert summary["max_held_after_close"] == 0
    assert len(summary["epochs"]) == 2
    assert len(summary["overlay_epochs"]) == 1
    assert summary["idle"]["cpu_percent"] == pytest.approx(0.33, abs=0.05)


def test_evaluate_soak_detects_rss_leak_in_service_and_overlay() -> None:
    samples = _healthy_run(rounds=3, with_restart=False)
    for idx, row in enumerate(samples):
        if row["kind"] == "cycle":
            row["service"]["rss_kib"] = 32_000 + idx * 12_000
    summary = soak.evaluate_soak(samples, duration_seconds=60)
    assert summary["passed"] is False
    assert any(f.startswith("rss_leak (service") for f in summary["failures"])

    overlay_samples = _healthy_run(rounds=3, with_restart=False, with_overlay=True)
    for idx, row in enumerate(overlay_samples):
        if row["overlay_host"] is not None:
            row["overlay_host"]["rss_kib"] = 14_000 + idx * 15_000
    overlay_summary = soak.evaluate_soak(overlay_samples, duration_seconds=60)
    assert overlay_summary["passed"] is False
    assert any(f.startswith("rss_leak (overlay_host") for f in overlay_summary["failures"])


def test_evaluate_soak_detects_fd_and_thread_leaks() -> None:
    fd_samples = _healthy_run(rounds=3, with_restart=False)
    for idx, row in enumerate(fd_samples):
        if row["kind"] == "cycle":
            row["service"]["fd_count"] = 24 + idx * 4
    fd_summary = soak.evaluate_soak(fd_samples, duration_seconds=60)
    assert fd_summary["passed"] is False
    assert any(f.startswith("fd_leak") for f in fd_summary["failures"])

    thread_samples = _healthy_run(rounds=3, with_restart=False)
    for idx, row in enumerate(thread_samples):
        if row["kind"] == "cycle":
            row["service"]["thread_count"] = 8 + idx * 3
    thread_summary = soak.evaluate_soak(thread_samples, duration_seconds=60)
    assert thread_summary["passed"] is False
    assert any(f.startswith("thread_leak") for f in thread_summary["failures"])


def test_evaluate_soak_detects_leaked_event_tap_and_held_input() -> None:
    tap_samples = _healthy_run(rounds=2, with_restart=False)
    tap_samples[3]["taps"] = 1
    tap_summary = soak.evaluate_soak(tap_samples, duration_seconds=60)
    assert tap_summary["passed"] is False
    assert tap_summary["max_taps_after_close"] == 1
    assert any(f.startswith("leaked_event_tap:") for f in tap_summary["failures"])

    held_samples = _healthy_run(rounds=2, with_restart=False)
    held_samples[-1]["held"] = 2
    held_summary = soak.evaluate_soak(held_samples, duration_seconds=60)
    assert held_summary["passed"] is False
    assert held_summary["max_held_after_close"] == 2
    assert any(f.startswith("held_input:") for f in held_summary["failures"])


def test_evaluate_soak_detects_press_mismatch_and_phase_failure() -> None:
    mismatch = _healthy_run(rounds=2, with_restart=False)
    mismatch[4]["observed_presses"] = mismatch[4]["expected_presses"] + 1
    summary = soak.evaluate_soak(mismatch, duration_seconds=60)
    assert summary["passed"] is False
    assert any(f.startswith("press_mismatch:") for f in summary["failures"])

    failed = _healthy_run(rounds=2, with_restart=False)
    failed[2]["outcome"] = "failed"
    failed[2]["error"] = "AssertionError: stale refusal missing"
    failed_summary = soak.evaluate_soak(failed, duration_seconds=60)
    assert failed_summary["passed"] is False
    assert any(f.startswith("phase_failed:") for f in failed_summary["failures"])


def test_evaluate_soak_detects_failed_idle_return() -> None:
    # Missing final idle sample
    no_idle = [row for row in _healthy_run(rounds=2, with_restart=False) if row["kind"] != "idle"]
    summary = soak.evaluate_soak(no_idle, duration_seconds=60)
    assert summary["passed"] is False
    assert any(f.startswith("failed_idle_return:") for f in summary["failures"])

    # High CPU burn during idle cooldown window
    hot_idle = _healthy_run(rounds=2, with_restart=False)
    hot_idle[-1]["service"]["cpu_seconds"] = hot_idle[-2]["service"]["cpu_seconds"] + 1.8
    hot_summary = soak.evaluate_soak(hot_idle, duration_seconds=60)
    assert hot_summary["passed"] is False
    assert hot_summary["idle"]["cpu_percent"] == pytest.approx(30.0, abs=0.1)
    assert any("idle CPU" in f for f in hot_summary["failures"])

    # Idle FD retention above threshold
    fd_idle = _healthy_run(rounds=2, with_restart=False)
    fd_idle[-1]["service"]["fd_count"] = 80
    fd_summary = soak.evaluate_soak(fd_idle, duration_seconds=60)
    assert fd_summary["passed"] is False
    assert any("idle FDs" in f for f in fd_summary["failures"])


def test_evaluate_soak_detects_incomplete_samples_and_missing_cycle_kinds() -> None:
    assert soak.evaluate_soak([])["passed"] is False
    assert any("incomplete_sample" in f for f in soak.evaluate_soak([])["failures"])

    broken = deepcopy(_healthy_run(rounds=1, with_restart=False))
    broken[0]["service"] = None
    broken_summary = soak.evaluate_soak(broken, duration_seconds=60)
    assert broken_summary["passed"] is False
    assert any("incomplete_sample" in f for f in broken_summary["failures"])

    missing_field = deepcopy(_healthy_run(rounds=1, with_restart=False))
    del missing_field[0]["service"]["fd_count"]
    missing_summary = soak.evaluate_soak(missing_field, duration_seconds=60)
    assert missing_summary["passed"] is False
    assert any("fd_count" in f for f in missing_summary["failures"])

    # Only ran one cycle kind, missing the other three
    one_kind = [
        _sample(cycle_index=1, cycle_kind="full_sequence", expected_presses=4, elapsed_seconds=1.0),
        _sample(
            kind="idle_start",
            cycle_index=1,
            cycle_kind="idle_cooldown_start",
            expected_presses=4,
            elapsed_seconds=1.2,
        ),
        _sample(
            kind="idle",
            cycle_index=1,
            cycle_kind="idle_cooldown",
            expected_presses=4,
            elapsed_seconds=5.2,
        ),
    ]
    kind_summary = soak.evaluate_soak(one_kind, duration_seconds=20)
    assert kind_summary["passed"] is False
    assert any("missing cycle kinds" in f for f in kind_summary["failures"])


def test_managed_daemon_stop_reaps_direct_child_and_checks_socket_release(
    tmp_path: Path,
) -> None:
    endpoint = tmp_path / "service.sock"
    log_path = tmp_path / "daemon.log"
    child_code = (
        "import pathlib, signal, sys, time\n"
        "p = pathlib.Path(sys.argv[1])\n"
        "def _term(_signum, _frame):\n"
        "    p.unlink(missing_ok=True)\n"
        "    sys.exit(0)\n"
        "signal.signal(signal.SIGTERM, _term)\n"
        "p.write_text('open')\n"
        "while True:\n"
        "    time.sleep(0.05)\n"
    )
    with log_path.open("w") as log:
        daemon = soak.ManagedDaemon(tmp_path, endpoint, {}, log)
        daemon.proc = subprocess.Popen(
            [sys.executable, "-c", child_code, str(endpoint)],
            stdout=log,
            stderr=subprocess.STDOUT,
            text=True,
        )
        soak.wait_for(endpoint.exists, "mock socket file", 5)
        proc = daemon.proc
        daemon.stop(timeout=5.0)
        assert daemon.proc is None
        assert proc.poll() == 0
        assert not endpoint.exists()
