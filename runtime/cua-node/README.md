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
`SKY_CUA_MCP_CALLER_PROVENANCE` accepts only `codex_desktop`, `openclaw`,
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
`acornWalk`, `canvas`, `pdfjs`, `pixelmatch`, `playwright`, `sharp`, and
`tesseract`. The Acorn pair is intended for structural inspection of generated
or minified JavaScript; repository source should continue to use LSP or
ast-grep where possible.

## Mac host registration

On Apple Silicon, [build the standalone archive](../../README.md#build-and-install)
or use an existing Darwin arm64 archive. Extract it and run
`python3 install.py install` from the extracted directory with Python 3.12 or
newer. The installer replaces the managed tree and creates the launcher
symlink at `~/.local/bin/node_repl`. It leaves MCP registration to the host.

Register one stdio server named `node_repl`. Set its command to the absolute
path of `~/.local/share/sky-cua/bin/node_repl`, expanding `~` before saving.
Use no arguments or environment overrides. Remove any previous app-specific
command, browser-service settings and Node paths from this entry. Keep the
stable path even with custom XDG storage. Launch outside a project when
checking pinned versions because local dependencies can take precedence.

Restart the host and check that discovery lists exactly `js`, `js_reset`
and `js_add_node_module_dir`. Run `nodeRepl.write(6 * 7)` with `js` and expect
`42`. Register project packages by passing an absolute `node_modules` directory
as `path` to `js_add_node_module_dir`. The directory survives a kernel reset.
Register it again after restarting the server.

From this checkout, verify the installed launcher and all eight loaders with
Bun. The media check uses Playwright to fetch a fixture over loopback and
requires no browser process or pairing.

```sh
cd runtime/cua-node
root="$HOME/.local/share/sky-cua"
bun run acceptance:installed-transcript -- --runtime-root="$root" --json
bun run acceptance:repl -- --runtime-root="$root" --json
```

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
