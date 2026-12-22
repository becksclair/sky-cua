#!/usr/bin/env bash
set -euo pipefail

profile="${1:-kde-kwin-effect}"
shift || true
profile_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp/sky-cua-runtime}"
mkdir -p "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"

case "$profile" in
kde) profile=kde-kwin-effect ;;
computer-use) profile=wayland-pointer ;;
esac

script="$profile_dir/$profile.sh"
if [[ "$profile" == run-profile || "$profile" == _* || ! -f "$script" ]]; then
	printf 'unknown testing VM profile: %s\n' "$profile" >&2
	exit 64
fi
exec "$script" "$@"
