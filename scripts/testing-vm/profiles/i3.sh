#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "${BASH_SOURCE[0]}")/_session.sh"

export XDG_SESSION_TYPE=x11
export XDG_CURRENT_DESKTOP="${XDG_CURRENT_DESKTOP:-i3}"
export XDG_SESSION_DESKTOP="${XDG_SESSION_DESKTOP:-i3}"
export DESKTOP_SESSION="${DESKTOP_SESSION:-i3}"
unset WAYLAND_DISPLAY

x11_display_works || find_x11_display || export DISPLAY
if ! x11_display_works; then
  printf 'i3/X11 profile requires a reachable real X11 session display; DISPLAY=%s XAUTHORITY=%s\n' "${DISPLAY:-}" "${XAUTHORITY:-}" >&2
  exit 67
fi

export SKY_CUA_USE_PREBUILT_RUNTIMES=1
export SKY_CUA_OVERLAY_HOST_PATH="${SKY_CUA_OVERLAY_HOST_PATH:-/workspace/target/release/sky-cua-overlay-host}"

python scripts/live_agent_cursor_x11_overlay_smoke.py --current-display
