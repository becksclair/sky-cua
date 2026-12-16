"""Tests for the overlay spec code generator.

These tests exercise normal generation, idempotence, stale-file detection,
and strict validation without requiring a live desktop or Android runtime.
"""

from __future__ import annotations

import io
import shutil
import subprocess
import sys
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import pytest

import generate_overlay_spec as generator

REPO_ROOT = generator.REPO_ROOT


@pytest.fixture(autouse=True)
def isolated_generator(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Each worker can regenerate, remove or corrupt files without touching the checkout.
    for name in ("GENERATOR_PATH", "SPEC_PATH", "RUST_OUT", "KT_OUT"):
        source = getattr(generator, name)
        target = tmp_path / source.relative_to(REPO_ROOT)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        monkeypatch.setattr(generator, name, target)
    monkeypatch.setattr(generator, "REPO_ROOT", tmp_path)


def _run_generator(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    cmd = [str(generator.GENERATOR_PATH), *args]
    stdout, stderr = io.StringIO(), io.StringIO()
    with patch.object(sys, "argv", cmd), redirect_stdout(stdout), redirect_stderr(stderr):
        try:
            code = generator.main()
        except SystemExit as exc:
            assert isinstance(exc.code, int)
            code = exc.code
    result = subprocess.CompletedProcess(cmd, code, stdout.getvalue(), stderr.getvalue())
    if check:
        result.check_returncode()
    return result


def _load_spec() -> str:
    return generator.SPEC_PATH.read_text(encoding="utf-8")


def _write_spec(content: str) -> None:
    generator.SPEC_PATH.write_text(content, encoding="utf-8")


def test_generator_check_passes_when_files_are_fresh() -> None:
    # Ensure files are generated and current.
    _run_generator()
    result = subprocess.run(
        [sys.executable, str(generator.GENERATOR_PATH), "--check"],
        cwd=generator.REPO_ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    assert result.returncode == 0
    assert "up to date" in result.stdout


def test_generator_is_idempotent() -> None:
    _run_generator()
    first_rust = generator.RUST_OUT.read_text(encoding="utf-8")
    first_kt = generator.KT_OUT.read_text(encoding="utf-8")
    _run_generator()
    second_rust = generator.RUST_OUT.read_text(encoding="utf-8")
    second_kt = generator.KT_OUT.read_text(encoding="utf-8")
    assert first_rust == second_rust
    assert first_kt == second_kt


def test_motion_fixtures_are_identical_across_languages() -> None:
    # The Android overlay test consumes its own copy of the motion fixtures
    # under src/test/resources/, while the canonical copy lives in
    # resources/overlay/. Nothing regenerates the duplicate, so guard byte
    # equality here: a spec or fixture change that updates only one copy would
    # otherwise let the Android parity test silently assert against stale data.
    canonical = REPO_ROOT / "resources" / "overlay" / "agent_overlay_motion_fixtures.json"
    android_copy = (
        REPO_ROOT
        / "android"
        / "phone-companion"
        / "app"
        / "src"
        / "test"
        / "resources"
        / "overlay"
        / "agent_overlay_motion_fixtures.json"
    )
    assert canonical.read_bytes() == android_copy.read_bytes(), (
        "agent_overlay_motion_fixtures.json copies have diverged; re-sync the "
        "Android test copy from resources/overlay/."
    )


def test_check_fails_when_spec_changes() -> None:
    _run_generator()
    spec = _load_spec()
    # Mutate a value that does not violate range checks.
    spec = spec.replace("breathe_period_ms = 1600", "breathe_period_ms = 1700")
    _write_spec(spec)
    result = _run_generator("--check", check=False)
    assert result.returncode == 1
    assert "stale or missing" in result.stderr


def test_check_fails_when_generated_files_missing() -> None:
    _run_generator()
    generator.RUST_OUT.unlink()
    result = _run_generator("--check", check=False)
    assert result.returncode == 1


def test_rejects_unknown_top_level_key() -> None:
    spec = _load_spec()
    spec += "\n[unknown_section]\nfoo = 1\n"
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "unknown top-level keys" in result.stderr


def test_rejects_unknown_key_in_section() -> None:
    spec = _load_spec()
    spec = spec.replace(
        "[shared.timing]\n",
        "[shared.timing]\nunknown_timing_key_ms = 1\n",
    )
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "unknown keys" in result.stderr


def test_rejects_invalid_schema_version() -> None:
    spec = _load_spec()
    spec = spec.replace("schema_version = 1", "schema_version = 2")
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "schema_version must be 1" in result.stderr


def test_rejects_missing_required_key() -> None:
    spec = _load_spec()
    spec = spec.replace("min_gesture_duration_ms = 120\n", "")
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "missing required keys" in result.stderr


def test_rejects_missing_required_section() -> None:
    spec = _load_spec()
    start = spec.index("[shared.motion]\n")
    end = spec.index("\n[shared.effects]\n")
    spec = spec[:start] + spec[end + 1 :]
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "missing required keys in [shared]" in result.stderr
    assert "motion" in result.stderr


def test_rejects_negative_duration() -> None:
    spec = _load_spec()
    spec = spec.replace("min_gesture_duration_ms = 120", "min_gesture_duration_ms = -1")
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "min_gesture_duration_ms" in result.stderr


def test_rejects_alpha_out_of_range() -> None:
    spec = _load_spec()
    spec = spec.replace(
        "glow_baseline_min_alpha_0_1 = 0.55",
        "glow_baseline_min_alpha_0_1 = 1.5",
    )
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "glow_baseline_min_alpha_0_1" in result.stderr


def test_rejects_nonfinite_float() -> None:
    spec = _load_spec()
    spec = spec.replace(
        "cursor_max_speed_dp_per_s = 950.0",
        "cursor_max_speed_dp_per_s = nan",
    )
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "cursor_max_speed_dp_per_s" in result.stderr
    assert "finite" in result.stderr


def test_rejects_inconsistent_geometry() -> None:
    spec = _load_spec()
    spec = spec.replace(
        "ripple_min_logical_px = 20.0",
        "ripple_min_logical_px = 200.0",
    )
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "ripple_min_logical_px must be <= ripple_max_logical_px" in result.stderr


def test_rejects_excessive_gesture_points() -> None:
    spec = _load_spec()
    spec = spec.replace("max_gesture_points = 16", "max_gesture_points = 9999")
    _write_spec(spec)
    result = _run_generator(check=False)
    assert result.returncode == 1
    assert "max_gesture_points" in result.stderr


def test_generated_rust_contains_expected_constants() -> None:
    _run_generator()
    rust = generator.RUST_OUT.read_text(encoding="utf-8")
    assert "pub mod overlay_spec" in rust
    assert "pub const SCHEMA_VERSION: u32 = 1;" in rust
    assert "pub const MIN_GESTURE_DURATION_MS: u64 = 120;" in rust
    assert "pub const CURSOR_NOSE_DEG: f64 = -135.0;" in rust


def test_generated_kt_contains_expected_constants() -> None:
    _run_generator()
    kt = generator.KT_OUT.read_text(encoding="utf-8")
    assert "object OverlaySpec" in kt
    assert "const val SCHEMA_VERSION: Int = 1" in kt
    assert "const val MIN_GESTURE_DURATION_MS: Long = 120L" in kt
    assert "const val CURSOR_NOSE_DEG: Double = -135.0" in kt


def test_generator_uses_canonical_toml_by_default() -> None:
    result = _run_generator("--help", check=True)
    assert "TOML" in result.stdout or "overlay" in result.stdout
