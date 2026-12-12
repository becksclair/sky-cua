# Linux `cua_node` compliance

This directory is the compliance/provenance seam for the `linux-x64-glibc`
`cua_node` runtime. `../runtime-lock.json` and `../native-assets.lock.json`
bind the assembled production tree; `../tools/source-lock-truth.ts` verifies
those locks against the canonical first-party source build, the production
dependency graph, and this evidence before release assembly.

The machine-readable source of truth is [`policy.json`](./policy.json). It
contains every planned component, its settled disposition, notice references,
canonical source, external runtime requirements, and any open blocking gate.
[`provenance.json`](./provenance.json) records exact artifact evidence and what
still needs to be proven.

## Settled dispositions

- `routine-notice-clearance`: Node 26.15.0, npm 12.2.3, Corepack 0.37.0,
  Acorn 8.19.0, Acorn Walk 8.3.5, Playwright 1.66.0 and core, PDF.js
  6.5.438 plus CMaps/fonts, Tesseract.js and core 7.0.0, pixelmatch 8.0.0,
  sharp and its Linux addon, canvas's npm package, and first-party
  `@heliasar/sky-cua`.
- The tessdata `eng` and `osd` digests match the historical signed Arch evidence.
- `canvas-linux-x64-gnu` 1.2.1 is cleared as routine notice work by the locked,
  published Linux x64 glibc artifact and its exact composition evidence.

The policy is currently `clear` with no open release gate. The pinned
sharp-libvips package is cleared by npm SLSA provenance plus an operational
corresponding-source record that pins its upstream commit, the Linux build
scripts, the bundled libvips release, hash-pinned patches, every source
component, and notices.
Canvas 1.2.1 ships a CycloneDX inventory bound to the binary digest.
The source offer covers 131 Rust and 12 Skia-vendored components. Assembly
checks the installed addon, inventory and corresponding notice hashes.
The 0.1.91 self-build records are historical evidence only.
The Canvas JavaScript package declaration and shipped license are MIT; the
native lock separately binds the MIT package license plus the complete native,
Rust, and composition notices. PDF.js CMaps are BSD-3-Clause. The standard
fonts combine BSD-3-Clause Foxit data with OFL-1.1 Liberation fonts. Pixelmatch
8.0.0 and its ISC license are pinned in both the production graph and runtime
lock.

Upstream `cua_node` ships the Playwright JavaScript packages only. On Linux, a
supported system-installed Chromium-family executable is an external runtime
requirement. It is not redistributed and therefore is not a CycloneDX or SPDX
distribution component. Video recording and its media payload are outside this
runtime's scope.

`@heliasar/sky-cua` is represented as
`LicenseRef-Heliasar-Proprietary/UNLICENSED`. The SPDX document uses the valid
custom identifier `LicenseRef-Heliasar-Proprietary` and preserves the exact
project designation in `licenseComments` and extracted licensing information.

## Files and workflow

- [`notice-inventory.json`](./notice-inventory.json) records collected notices
  and hashes of license files delivered with installed packages. The collected sharp, Canvas, PDF data, and pixelmatch
  records live under [`notices/`](./notices/).
- `sharp-libvips-<version>-source-offer.json` is the operational
  corresponding-source/build/component record for the pinned
  `@img/sharp-libvips-linux-x64` version.
- [`canvas-1.2.1-evidence.json`](./canvas-1.2.1-evidence.json) inventories the
  publisher tarball, source and Skia revisions, Cargo lock, addon, packaged
  SBOM, [source offer](canvas-1.2.1-source-offer.json) and collected notices.
- [`provenance.template.json`](./provenance.template.json) is the per-component
  provenance record template.
- [`source-offer.template.md`](./source-offer.template.md) and
  [`source-offer-record.template.json`](./source-offer-record.template.json)
  are the corresponding-source/source-offer templates for LGPL and other
  evidence-gated components.
- [`generate.ts`](./generate.ts) deterministically generates
  [`sbom.cdx.json`](./sbom.cdx.json) and [`sbom.spdx.json`](./sbom.spdx.json).
  It uses a fixed timestamp, stable component sorting, and no network access.
- [`policy.schema.json`](./policy.schema.json) defines the policy contract;
  [`compliance.test.ts`](./compliance.test.ts) checks the cross-file invariants
  that the JSON schema alone cannot express.

From the repository root:

```sh
bun runtime/cua-node/compliance/generate.ts
bun test runtime/cua-node/compliance/compliance.test.ts
bun --cwd runtime/cua-node run verify:source-locks
bunx tsc -p runtime/cua-node/compliance/tsconfig.json --noEmit
```

The generated SBOMs reflect the current policy and immutable evidence records.

The host build writes Bun's module graph to `out/host-inputs.json`.
Acorn is already present in the installed package inventory. For the other
embedded modules (Ajv, fast-deep-equal, fast-uri, json-schema-traverse and
smol-toml), the source gate checks the Bun lock and license bytes. Assembly
checks that the graph matches the reviewed list, ships the license files under
`licenses/host`, and includes those components in the installed CycloneDX
document and the `host_bundle` section of `licenses/LICENSES.json`.
