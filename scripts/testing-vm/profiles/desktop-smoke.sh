#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/_session.sh"
require_wayland_session "desktop-smoke"

exec python scripts/live_desktop_smoke.py
