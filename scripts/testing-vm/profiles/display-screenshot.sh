#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/_session.sh"
require_graphical_session "display screenshot"

export SKY_CUA_DISPLAY_SCREENSHOT_REQUIRE_SECONDARY="${SKY_CUA_DISPLAY_SCREENSHOT_REQUIRE_SECONDARY:-0}"
exec python scripts/live_display_screenshot_smoke.py
