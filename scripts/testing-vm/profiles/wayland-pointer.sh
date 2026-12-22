#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/_session.sh"
require_wayland_session "visible Wayland pointer"

exec python scripts/live_wayland_pointer_smoke.py
