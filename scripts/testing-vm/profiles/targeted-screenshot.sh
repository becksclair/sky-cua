#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/_session.sh"
require_graphical_session "targeted screenshot"

exec python scripts/live_targeted_screenshot_smoke.py
