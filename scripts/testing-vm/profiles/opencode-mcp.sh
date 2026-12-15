#!/usr/bin/env bash
set -euo pipefail

export PATH="${HOME}/.local/bin:${PATH}"

if ! command -v opencode >/dev/null; then
	printf 'opencode is not installed in the testing VM\n' >&2
	exit 66
fi

remote_root="/workspace"
target_dir="${HOME}/.local/share/sky-cua"
install_policy_args=()
if [[ -n "${SKY_CUA_BROWSER_EVAL:-}" ]]; then
	install_policy_args+=(--browser-eval "${SKY_CUA_BROWSER_EVAL}")
fi
if [[ -n "${SKY_CUA_MODEL_SUPPORTS_IMAGES:-}" ]]; then
	install_policy_args+=(--model-supports-images "${SKY_CUA_MODEL_SUPPORTS_IMAGES}")
fi

# Start from an empty guest config, so an earlier provider override or plugin
# cannot change the model route. Credentials live elsewhere and stay untouched.
opencode_config="${HOME}/.config/opencode"
rm -rf "${opencode_config}"
mkdir -p "${opencode_config}"

# Stop before installing anything if the guest has no approved model route.
python3 "${remote_root}/scripts/live_agent_mcp_smoke.py" --agent opencode --mode route

# Install sky-cua MCP server for OpenCode
python3 "${remote_root}/scripts/install_mcp_server.py" \
	--host opencode \
	--target-dir "${target_dir}" \
	--restart-runtime \
	"${install_policy_args[@]}"

# The smoke runs OpenCode from a neutral directory, so register sky-cua globally.
cp "${target_dir}/opencode.json" "${opencode_config}/opencode.json"

# Ensure skills are discoverable by OpenCode
# The plugin install already bundles them; verify path exists
plugin_skills="${HOME}/.codex/plugins/cache/local/sky-cua/local/skills"
if [[ ! -d "${plugin_skills}" ]]; then
	# Fallback: copy skills directly into OpenCode skills path
	mkdir -p "${HOME}/.codex/skills"
	for skill in computer-use browser-use; do
		rm -rf "${HOME}/.codex/skills/${skill}"
		cp -r "${remote_root}/skills/${skill}" "${HOME}/.codex/skills/"
	done
fi

# Minimal wiring check: prove OpenCode sees the sky-cua schema and one read-only
# tool call succeeds. Substantive tool-use coverage is the codex-cua profile.
python3 "${remote_root}/scripts/live_agent_mcp_smoke.py" --agent opencode --mode wiring || exit 1
