"""Shared pytest fixtures for the scripts test suite."""

from __future__ import annotations

from pathlib import Path

import pytest


@pytest.fixture(autouse=True)
def hermetic_machine_config(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    """Keep tests away from the developer's real machine config.

    Installer tests may seed Browse mode and the caller socket from the
    environment. Always redirect those writes to a disposable file.
    """
    monkeypatch.setenv("SKY_CUA_CONFIG_PATH", str(tmp_path / "sky-cua-test-machine-config.toml"))
