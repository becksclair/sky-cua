#!/usr/bin/env bash
set -euo pipefail

# Update Pi in the Arch testing VM.
# Nothing is copied from the host: no config, credentials or sessions. The guest
# keeps its own OpenAI account login, and the pi-mcp profile writes the guest
# config. Log in once inside the guest with `pi auth login openai`.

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
export PATH="${HOME}/.local/bin:${PATH}"
# The provisioner installs Pi globally as root, so prefer passwordless sudo
# before falling back to a user-writable prefix. Pi has a built-in MCP client.
sudo -n npm install -g @earendil-works/pi-coding-agent@latest || npm install -g --prefix ~/.local @earendil-works/pi-coding-agent@latest
pi --version'
