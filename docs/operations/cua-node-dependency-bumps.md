# CUA Node pinned dependency bumps

The packages overlaid onto the `cua_node` migration seed (`sharp`,
`@img/sharp-linux-x64`, `@img/sharp-libvips-linux-x64`, `semver`, `acorn`,
`acorn-walk`) are pinned by content hash and by compliance evidence, not only
by version. A Dependabot PR for them changes `runtime/cua-node/package.json`
and `bun.lock` only. The `cua-node-pinned` Dependabot groups make the set
arrive in one PR, because `sharp` and its `@img` packages must move together.

## Sources of truth

- `runtime/cua-node/production/package.json`: the declared production pins.
  Harnesses, the model-documentation inventory, and the compliance tests
  derive versions from it.
- `runtime/cua-node/prepared-imports.lock.json`: one reviewed record per
  overlaid package with its version, license, npm integrity, raw installed
  tree hash (`source_tree`, checked by every assembly), and assembled tree
  hash (`assembled_tree`, checked by `tools/source-lock-truth.ts` against the
  lock templates).
- Compliance evidence under `runtime/cua-node/compliance/` stays
  hand-maintained.

## Finishing a bump PR

1. Check out the Dependabot branch with the cached migration seed available.
2. Run `uv run python scripts/refresh_cua_node_pins.py`. It runs a frozen Bun
   install, re-pins `prepared-imports.lock.json` from `bun.lock` and the
   installed trees, syncs `production/package.json` and
   `production/package-lock.json`, rebuilds the host bundle, runs a
   development assembly, and splices the assembled hashes into
   `runtime-lock.json`, `native-assets.lock.json`, and the prepared lock.
3. Resolve every `needs human update:` line it prints: policy and provenance
   versions, re-collected version-named notices, `toolbox.md` prose, and for
   a libvips bump a new `sharp-libvips-<version>-source-offer.json` and NOTICE
   researched from the upstream attestation and build recipe. A libvips bump
   cannot be assembled until that evidence exists, so rerun the script after
   adding it.
4. Rerun the script until it exits 0 (it then regenerates the SBOMs), run the
   `runtime/cua-node` and Python suites, and commit.

Never run the refresh script in CI: CI must only compare these pins with
independently produced artifacts (Bun's install-time integrity check, the
assembly tree re-hash, and generated lock records).

## Provision or replace the seed

The [December baseline](cua-node-2026-12.md) supersedes the July seed.
The legacy migration commit identifies the original project import. No file
from a ChatGPT or Codex installation is needed for this build.

Build natively on Linux x86-64 glibc (GNU binutils and a C compiler) or
Apple Silicon (Xcode Command Line Tools, including clang, otool and codesign).
Use Python 3.14, Git, Bun 1.4.5 and Node 26.15.0. Start in a clean checkout. Use a
fresh directory outside it for each candidate. Only preparation needs network
access. Retain the verified archives for future offline builds.

```sh
work=$(mktemp -d)
export SKY_CUA_CUA_NODE_CACHE_ROOT="$work/cache"
for dir in runtime/cua-node packages/browser-use packages/sky-cua-js; do
  bun install --cwd="$dir" --frozen-lockfile
done
python scripts/prepare_cua_node_seed.py --archives "$work/archives" --output "$work/seed"
# Disconnect the network here. Rebuild only from the archive directory.
python scripts/prepare_cua_node_seed.py --offline --archives "$work/archives" --output "$work/replay"
python scripts/assemble_cua_node.py --seed-runtime "$work/replay" --output-root "$work/installed" --json
python scripts/assemble_cua_node.py --check --output-root "$work/installed" --json
```

The seed and assembly commands select the running machine. An explicit
`--target darwin-arm64` or `--target linux-x64-glibc` must match it.
Keep `SKY_CUA_CUA_NODE_CACHE_ROOT` set when running `python install.py build`
or `just verify-macos-smokes packaging`. Each platform has a separate cache
pointer. The Mac smoke installs the archive in a disposable guest and runs
the installed launcher with a fresh home and only system tools on PATH.

For shared dependency changes repeat the update on both platforms. Keep
Linux inputs in `runtime/cua-node/` and Darwin inputs in its `darwin-arm64/`
subdirectory. Check the target's Canvas, sharp and libvips npm subjects,
native file hashes and corresponding source offers. Shared Canvas notices
cover the common publisher SBOM dependency graph.

For a bump, update the Node release archive SHA-256 from the release checksums,
Node version and launcher, toolchain, engines, contracts and acceptance pins
together. Resolve the third-party production dependencies with the selected
npm on the target using package-lock-only mode and disabled lifecycle scripts.
Resolve without the local Sky tarball, then restore its file locator and the
SHA-512 of the deterministic pack. Retain only the target platform packages
and **all** npm inBundle entries, including optional ones. Compare the whole
graph with the published dependency ranges and tarball SHA-512s.
The provisioner reads these exact registry names, versions and integrity
values. It skips first-party packages, prepared imports and npm's embedded
packages. A new nested dependency outside npm requires extending that
provisioner before updating the seed.

Review the archive and license for each new data input. PDF.js data comes
from its locked tarball with the four Liberation faces replaced in both
locations. Verify the font archive and OFL text separately. Pin each language
file by digest. For Canvas, compare the npm provenance subject with the tarball,
the publisher SBOM subject with the native file, and the component graph with
the source offer and notices. Regenerate the native evidence hashes and collect
the exact installed notice hashes. The assembler compares them before launch.

Compare the two seed reports, then update the three seed constants in
`scripts/_cua_node_inputs.py`. Use `--allow-development-dirty` only to inspect a
candidate while updating the locks. Compare generated `share/locks` with both
source templates, including native audits, transitive packages, npm, Corepack
and first-party outputs. Reconcile reviewed differences, then run the refresh
procedure above. Keep the two source locks in the assembler's two-space JSON
format so the manifest binds the exact same bytes. Repeat without the dirty
flag at the clean producer commit and run the acceptance commands in the
baseline report.
