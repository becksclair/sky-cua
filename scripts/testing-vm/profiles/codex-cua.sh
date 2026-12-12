#!/usr/bin/env bash
set -euo pipefail

# Heavy single-run codex tool-use profile: drives the full computer-use and
# browser-use surface in one codex exec run, then writes a deterministic
# coverage summary. Configure a paired disposable Browse profile in the VM.
#
# Auth: codex exec authenticates from the VM's own ~/.codex/auth.json (copied
# from the host via SKY_CUA_COPY_CODEX_SETTINGS). This profile is intentionally
# absent from AGENT_AUTH_PROFILES in run_gui_testing_vm_smoke.py, so no host
# AGENT_AUTH_ENV_KEYS are forwarded for it (it needs none). Re-scp ~/.codex to
# the VM when that auth is stale; see the testing-vm codex auth runbook.

export PATH="/opt/codex-desktop/resources:${HOME}/.local/bin:${PATH}"

if ! command -v codex >/dev/null; then
	printf 'codex CLI not found on PATH (expected /opt/codex-desktop/resources/codex)\n' >&2
	exit 66
fi
if ! command -v browse >/dev/null; then
    printf 'Configure OpenCode Browse and pair the VM test profile first.\n' >&2
    exit 66
fi
if [[ -z "${WAYLAND_DISPLAY:-}" || ! -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then
	printf 'codex-cua profile requires a real Wayland session socket: %s/%s\n' \
		"$XDG_RUNTIME_DIR" "${WAYLAND_DISPLAY:-}" >&2
	exit 67
fi

remote_root="$(cd "$(dirname "$0")/../../.." && pwd)"

python3 "${remote_root}/scripts/live_codex_cua_smoke.py" --plugin-bundle "$remote_root/target/codex-cua-plugin" "$@"
