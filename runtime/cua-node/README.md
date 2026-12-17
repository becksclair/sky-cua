# sky-cua `node_repl` runtime

This package is the sky-cua-owned source for the Linux x86-64 glibc
and Apple Silicon `node_repl` MCP server. Bun builds the first-party TypeScript host and Node
26.15.0 runs the built host plus its private persistent VM kernel child.

The public MCP surface is exactly `js`, `js_reset`, and
`js_add_node_module_dir`. The [Sky contract](contracts/repl.contract.json) owns
discovery. Only a trusted host filtering model discovery and dispatch may
opt into `--host-hooks` and send `turn_ended`. See the [black-box
comparison](contracts/2026-12-12.md) for the cleanup contract and differences.

Sky clones supplied MCP `_meta` and adds `toolTitle` when js has a title. When a caller omits `_meta`, the MCP process creates one stable
session identity, a fresh turn identity for each `tools/call`, and records
`caller_provenance`, `initialize.clientInfo`, and `identity_synthetic: true`.
`SKY_CUA_MCP_CALLER_PROVENANCE` accepts only `codex_desktop`,
`opencode`, or `direct_mcp`.

The package does not start or restart the sky-cua daemon. The bundled
`@heliasar/sky-cua` facade connects directly to the already-running service.
On Apple Silicon, import `{ sky }` and use the [macOS window API](../../packages/sky-cua-js/README.md#macos)
with the current REPL session and turn metadata.
The canonical sibling `@heliasar/browser-use` package is an integration input,
not copied source; package-local Browser trust tests consume its exact built
bytes through `CUA_NODE_BROWSER_CLIENT_PATH` or the repository default.

An installed `bin/node_repl` is self-contained: the native launcher executes
its sibling `bin/node`, and the host discovers the adjacent runtime manifest,
module root, and trusted Browser hashes. Release, Node, module-root, and Browser
client environment variables are optional diagnostic or development overrides,
not normal startup requirements.

Build on the target machine. Linux locks live here and Apple Silicon locks
under `darwin-arm64/`. Each target pins its own Node archive, native npm
packages, dependency audit and notices. See the [seed and offline build
instructions](../../docs/operations/cua-node-dependency-bumps.md).

Pinned lazy loaders are available through `nodeRepl.loaders` for `acorn`,
`acornWalk`, `canvas`, `office`, `pdfjs`, `pixelmatch`, `playwright`, `sharp`, and
`tesseract`. The Acorn pair is intended for structural inspection of generated
or minified JavaScript; repository source should continue to use LSP or
ast-grep where possible. The `office` loader provides OOXML `.docx`/`.xlsx`/`.pptx`
read/write and Markdown-to-`.pdf` generation via Playwright and system Chromium.

## Mac host registration

On Apple Silicon, quit the host before upgrading. Extract a complete
[Darwin arm64 archive](../../README.md#build-and-install) outside the install
tree and run `python3 install.py install` there with Python 3.12 or newer.
Use the same home and XDG data location as before. A standalone Node
component without `RELEASE.json` can upgrade in place at the default
`~/.local/share/sky-cua` directory. A symlink to a Node-only root,
a raw MCP install or a launcher pointing into a checkout can be refused.
Inspect the reported path, move it aside as a backup and retry.

The installer verifies the replacement, links the desktop and browser
skills under `~/.agents/skills` and adds launchers in `~/.local/bin`.
It leaves MCP registration and Browse pairing to you.

Configure two stdio servers. In Codex, edit the existing entries in
`~/.codex/config.toml`, adding only missing entries. Replace `/Users/example`
with your absolute home path. Keep these stable paths with custom XDG
storage. Remove duplicate registrations from project or plugin settings
and old Node, service or checkout overrides from these entries.

```toml
[mcp_servers.computer-use]
command = "/Users/example/.local/share/sky-cua/bin/sky-cua-client"
args = ["mcp"]

[mcp_servers.node_repl]
command = "/Users/example/.local/share/sky-cua/bin/node_repl"
```

Restart the host outside a checkout. In a new session verify one enabled
`computer-use` skill mentioning macOS and the `browser-use` skill when
enabled. Check one registration each for `computer-use` (including `doctor`,
`observe` and `desktop_keyboard`) and `node_repl` (exactly `js`, `js_reset`
and `js_add_node_module_dir`). Run `doctor` first to start the installed
service and check [Mac permissions](../../docs/features/macos-desktop-backend.md#permissions-and-signing).
In `js`, run `const {sky} = await import('@heliasar/sky-cua'); nodeRepl.write(await sky.list_apps())`.
Arithmetic can work even when this reports `SKY_CUA_TARGET_UNAVAILABLE`
on the old placeholder. Check the command paths, reinstall the complete
archive and restart the host in that case. For [Browse](../../docs/features/opencode-browse.md),
check the selected profile before opening tabs. Restore the original pairing
if it is missing or changed.

Register project packages by passing an absolute `node_modules` directory
as `path` to `js_add_node_module_dir`. The directory survives a kernel reset.
Register it again after restarting the server.

From this checkout, verify the installed launcher and all nine loaders with
Bun. The media check uses Playwright to fetch a fixture over loopback and
renders Markdown to PDF via the system Chrome-family browser without requiring
browser pairing.

```sh
cd runtime/cua-node
root="$HOME/.local/share/sky-cua"
bun run acceptance:installed-transcript -- --runtime-root="$root" --json
bun run acceptance:repl -- --runtime-root="$root" --json
```

### Disposable Mac upgrade check

From a clean checkout with the pinned seed available, run the following
with Python 3.12 or newer. The old component comes from #112. The host
stages the standalone arm64 Codex CLI from PATH or
`MACOS_QA_CODEX_BINARY`. No provider login is required.

```sh
work=$(mktemp -d)
git clone --no-hardlinks --no-checkout . "$work/legacy"
(
  set -e
  cd "$work/legacy"
  git checkout --detach 18d7115a9932a95c67edfe49e5fea2a4c7b5af6a
  for dir in runtime/cua-node packages/browser-use packages/sky-cua-js; do
    bun install --frozen-lockfile --cwd="$PWD/$dir"
  done
  python3 scripts/assemble_cua_node.py --output-root "$work/node-only"
  COPYFILE_DISABLE=1 tar -czf "$work/node-only.tar.gz" -C "$work/node-only" .
)
export MACOS_QA_NODE_ONLY="$work/node-only.tar.gz"
SKY_CUA_MACOS_SIGNING_IDENTITY=- python3 install.py build
export MACOS_QA_ARCHIVE="$PWD/dist/sky-cua-darwin-arm64.tar.gz"
git rev-parse HEAD
shasum -a 256 "$MACOS_QA_ARCHIVE"
just verify-macos-smokes packaging
just verify-macos-smokes upgrade-denied
```

Start in a fresh Sky Box guest. Packaging checks a temporary home.
`upgrade-denied` needs the guest's stable root empty. It checks a rejected
upgrade, upgrades the working REPL and starts two fresh Codex hosts.
Before granting access, verify both capture refusals and an unchanged
fixture. With permission, grant the installed guest service Screen
Recording, run `just verify-macos-smokes cua-screen-only`, then grant it
Accessibility and run `just verify-macos-smokes upgrade` on the same lease.
The two servers must share one service peer and increment only the target
window's counter, once each. Keep `MACOS_QA_ARCHIVE` set for `launch`, all
`cua` suites and the [Browse fixture](../../docs/features/opencode-browse.md#disposable-acceptance).
Keeping `MACOS_QA_NODE_ONLY` set for Browse also checks both saved profile
bindings across upgrade and restart with a mismatched identity refusal.
Compare each guest's `evidence/archive.json` against the clean commit and
digest and check `release_eligible` before using that archive.

## Development

Run the focused source gates from this directory:

    bun install --frozen-lockfile
    bun run verify

Verify an assembled Apple Silicon component from this directory.

    bun run verify:runtime -- --root=/absolute/path/to/cua_node \
      --target=darwin-arm64 \
      --enforce-lock=darwin-arm64/runtime-lock.json \
      --enforce-lock=darwin-arm64/native-assets.lock.json

For Linux x86-64 glibc, use the Linux locks and acceptance commands.

    bun run verify:runtime -- --root=/absolute/path/to/cua_node \
      --enforce-lock=runtime-lock.json \
      --enforce-lock=native-assets.lock.json
    bun run acceptance:repl -- --runtime-root=/absolute/path/to/cua_node --json
    bun run acceptance:full -- --runtime-root=/absolute/path/to/cua_node \
      --target=linux-x64 --network=disabled --empty-user-cache --json

The [current baseline](../../docs/operations/cua-node-2026-12.md) rebuilds the
seed from public inputs and the first-party packages from this checkout.

The original migration input was Codex Desktop commit
`65c69a3f1afc9f81274189901bc72e80682ea03a` plus its preserved dirty
`runtime/cua-node/**` files on 2026-07-20. The pre-copy inventory covered 151
tracked, modified, or untracked runtime/provenance files and had SHA-256 list
digest `f00172d7dbc9a58683c92039998b2cee5107286f882179386f9513f8de18c19c`.
The recovered upstream Linux `resources/node_repl` evidence binary was
10,416,696 bytes with SHA-256
`ac14a0d1483a2b33622c96bb12ecdab9fd8b31fb73a63ec6d2ba51dfeebfa27a`;
it is evidence only and is not a runtime dependency.
