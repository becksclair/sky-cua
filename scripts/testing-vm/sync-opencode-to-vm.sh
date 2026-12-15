#!/usr/bin/env bash
set -euo pipefail

# Update OpenCode in the Arch testing VM.
# Nothing is copied from the host: no config, credentials or history. The guest
# keeps its own OpenAI account login, and the opencode-mcp profile writes the
# guest config. Log in once inside the guest with `opencode auth login`.

host="${SKY_CUA_TESTING_VM_HOST:-127.0.0.1}"
port="${SKY_CUA_TESTING_VM_PORT:-22222}"
user="${SKY_CUA_TESTING_VM_USER:-skycua}"
known_hosts="${SKY_CUA_TESTING_VM_KNOWN_HOSTS:-artifacts/testing-vm/known_hosts}"

ssh_options=(
	-p "${port}"
	-o BatchMode=yes
	-o ConnectTimeout=8
	-o StrictHostKeyChecking=no
	-o "UserKnownHostsFile=${known_hosts}"
)

ssh "${ssh_options[@]}" "${user}@${host}" 'set -euo pipefail
export PATH="$HOME/.local/bin:$PATH"
# The provisioner installs OpenCode globally as root, so prefer passwordless sudo
# before falling back to a user-writable prefix.
sudo -n npm install -g opencode-ai@latest || npm install -g --prefix ~/.local opencode-ai@latest || printf "warning: opencode update failed; continuing with existing install\n" >&2
opencode --version'
