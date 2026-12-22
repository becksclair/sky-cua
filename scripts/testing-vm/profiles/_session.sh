# shellcheck shell=bash
# Sourced by the profiles that need the guest's real desktop session.

require_wayland_session() {
  if [[ -z "${WAYLAND_DISPLAY:-}" || ! -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then
    printf '%s profile requires a real Wayland session socket: %s/%s\n' \
      "$1" "$XDG_RUNTIME_DIR" "${WAYLAND_DISPLAY:-}" >&2
    exit 67
  fi
}

x11_display_works() {
  [[ -n "${DISPLAY:-}" ]] && xdpyinfo >/dev/null 2>&1
}

# Point DISPLAY at the running Xorg server, with a copy of its access cookie.
find_x11_display() {
  local xorg_args server_auth cookie host_name name
  xorg_args="$(ps -eo args | grep -E '/Xorg .* :[0-9]+' | grep -v grep | tail -1 || true)"
  DISPLAY="$(printf '%s\n' "$xorg_args" | sed -n 's/.*\(:[0-9][0-9]*\).*/\1/p')"
  server_auth="$(printf '%s\n' "$xorg_args" | sed -n 's/.* -auth \([^ ]*\).*/\1/p')"
  [[ -n "$DISPLAY" && -f "$server_auth" ]] || return 1

  cookie="$(xauth -f "$server_auth" list | head -1 | sed 's/.*MIT-MAGIC-COOKIE-1  //')" || {
    printf 'cannot read the Xorg access cookie: %s\n' "$server_auth" >&2
    exit 1
  }
  # One file for each profile, so that profiles that overlap keep their access.
  export DISPLAY XAUTHORITY="$XDG_RUNTIME_DIR/sky-cua-$(basename "$0" .sh).Xauthority"
  rm -f "$XAUTHORITY"
  touch "$XAUTHORITY"
  host_name="$(cat /proc/sys/kernel/hostname 2>/dev/null || printf localhost)"
  for name in "${host_name}/unix${DISPLAY}" "$DISPLAY"; do
    xauth -f "$XAUTHORITY" add "$name" MIT-MAGIC-COOKIE-1 "$cookie" >/dev/null 2>&1 || true
  done
}

# Use the live Wayland session, or else the X11 one. An i3 session is always X11.
require_graphical_session() {
  local desktop_hint="${XDG_CURRENT_DESKTOP:-} ${XDG_SESSION_DESKTOP:-} ${DESKTOP_SESSION:-}"
  if [[ "${desktop_hint,,}" == *i3* ]]; then
    export XDG_SESSION_TYPE=x11
    unset WAYLAND_DISPLAY
  fi

  if [[ -n "${WAYLAND_DISPLAY:-}" && -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then
    export XDG_SESSION_TYPE=wayland
  elif x11_display_works || find_x11_display; then
    export XDG_SESSION_TYPE=x11
    unset WAYLAND_DISPLAY
  else
    printf '%s profile requires a real Wayland or X11 session; WAYLAND_DISPLAY=%s DISPLAY=%s XAUTHORITY=%s\n' \
      "$1" "${WAYLAND_DISPLAY:-}" "${DISPLAY:-}" "${XAUTHORITY:-}" >&2
    exit 67
  fi
}
