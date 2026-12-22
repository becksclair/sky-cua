#!/usr/bin/env python3
"""Operator-run Kate smoke for heuristics-backed editor replacement."""

from _app_smoke import run_editor_smoke

if __name__ == "__main__":
    raise SystemExit(run_editor_smoke("Kate", ["kate", "--new", "--block"]))
