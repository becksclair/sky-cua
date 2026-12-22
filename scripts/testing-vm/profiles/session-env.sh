#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/_session.sh"
require_wayland_session "session-env"

exec python scripts/live_session_env_smoke.py
