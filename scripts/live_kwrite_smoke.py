#!/usr/bin/env python3
"""Operator-run KWrite smoke for heuristics-backed editor replacement."""

from _app_smoke import run_editor_smoke

if __name__ == "__main__":
    raise SystemExit(run_editor_smoke("KWrite", ["kwrite"], desktop_file_id="kwrite.desktop"))
