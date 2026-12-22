#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/_session.sh"
require_wayland_session "text-readback"

exec python scripts/live_text_readback_smoke.py
