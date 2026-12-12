# Linux x64 glibc runtime baseline, 2026-12-12

The [Node release index](https://nodejs.org/dist/index.json) identifies
26.15.0 as the newest LTS and 24.24.0 as the prior LTS patch. The
[official checksums](https://nodejs.org/dist/v26.15.0/SHASUMS256.txt)
bind the Linux archive. The selected Node ABI is 147. We use the standalone
npm release in place of the archive's npm 11.21.3. See the [production
lock](../../runtime/cua-node/production/package-lock.json) for all 179 package
paths and the [seed procedure](cua-node-dependency-bumps.md) for reproduction.

## Registry and release choices

The candidate column uses stable releases from the [npm registry](https://registry.npmjs.org/)
and publisher data. A pair in one row moves together.

| Input | Previous | Candidate | Selected |
| --- | --- | --- | --- |
| Node | 24.14.0 | 26.15.0 | 26.15.0 |
| npm | 11.9.0 | 12.2.3 | 12.2.3 |
| Corepack | 0.34.6 | 0.37.0 | 0.37.0 |
| Bun / Bun typings | 1.4.4 / 1.4.3 | 1.4.5 | 1.4.5 |
| TypeScript | 7.0.2 | 7.0.2 | 7.0.2 |
| Node typings | 26.1.1 | 26.6.12 | 26.6.11 |
| undici-types | 8.3.0 | 8.14.1 | 8.9.0 |
| fast-uri / tslib | 3.1.8 / 2.8.1 | 3.1.9 / 2.9.1 | 3.1.9 / 2.9.1 |
| AJV / smol-toml | 8.20.0 / 1.9.1 | 8.20.0 / 1.9.1 | 8.20.0 / 1.9.1 |
| Playwright / core | 1.57.0 | 1.66.0 | 1.66.0 |
| PDF.js / CMaps / standard fonts | 5.4.624 | 6.5.438 | 6.5.438 with OFL Liberation Sans 2.1.5 |
| Canvas / Linux GNU addon | 0.1.91 | 1.2.1 | 1.2.1 |
| pixelmatch | 7.1.0 | 8.0.0 | 8.0.0 |
| sharp / Linux addon | 0.35.5 | 0.35.6 | 0.35.6 |
| sharp-libvips Linux | 1.3.4 | 1.3.5 | 1.3.5 |
| semver | 7.8.5 | 7.8.6 | 7.8.6 |
| Acorn / walk | 8.19.0 / 8.3.5 | 8.19.2 / 8.3.5 | 8.19.0 / 8.3.5 |
| Tesseract.js / core | 7.0.0 | 7.0.0 / 7.0.0 | 7.0.0 |
| tessdata eng / osd | 4.1.0 | 4.1.0 | 4.1.0 |
| jpeg-js / pngjs | unlisted | 0.4.4 / 7.0.0 | 0.4.4 / 7.0.0 |

On the check date, Bun rejected Acorn 8.19.2 and Node typings 26.6.12 under
the seven-day publication delay. Reproduce in separate empty directories with
`bun add --ignore-scripts --minimum-release-age 604800 acorn@8.19.2` and
the same command for `@types/node@26.6.12`. The diagnostic names
`blocked by minimum-release-age: 604800 seconds`. This is time-dependent.
The selected Node typings require undici-types ~8.9.0.

[Core's latest tag](https://registry.npmjs.org/tesseract.js-core/latest)
pointed at 6.1.2. [Tesseract.js 7](https://registry.npmjs.org/tesseract.js/7.0.0)
requires ^7.0.0. Its other dependencies require node-fetch ^2.6.9 and
regenerator-runtime ^0.13.3. These select 2.7.0 and 0.13.11, excluding 3.3.2 and
0.14.1. node-fetch requires whatwg-url ^5.0.0 (5.0.0 versus 17.3.1), which
requires tr46 ~0.0.3 and webidl-conversions ^3.0.0 (0.0.3 and 3.0.1 versus
7.0.0 and 8.0.1). Reproduce with `npm view <parent>@<selected> dependencies`
for each parent, or inspect the corresponding lock entry offline.

The previous production lock omitted these transitive versions. The remaining
registry candidates and selections coincide for @img/colour 1.1.0, detect-libc
2.1.2, bmp-js 0.1.0, idb-keyval 6.3.0, is-url 1.2.4, opencollective-postinstall
2.0.3, wasm-feature-detect 1.10.1 and zlibjs 0.3.1. npm 12.2.3 ships 147
embedded dependencies. Its tarball fixes their versions as a unit, including
optional iconv-lite and safer-buffer. Assembly compares every installed name,
path and version with the lock, plus the separately built Browser client 1.0.0.
The deterministic Sky facade stays at 0.1.0.

## Offline verification

Run `just verify-js` with the selected Node and Bun. After following the
[seed procedure](cua-node-dependency-bumps.md), on Linux x86-64 with an
external Chromium executable and no network, run from `runtime/cua-node`:

```sh
bun run verify:source-locks
bun run verify:runtime -- --root="$work/installed" --enforce-lock=runtime-lock.json --enforce-lock=native-assets.lock.json --json
bun run acceptance:installed-transcript -- --runtime-root="$work/installed" --json
bun run acceptance:repl -- --runtime-root="$work/installed" --json
bun run acceptance:full -- --runtime-root="$work/installed" --target=linux-x64 --network=disabled --empty-user-cache --chromium-executable=/usr/bin/chromium --json
```

The macOS and Linux preparations produced 3,243 files, 349,693,593 bytes and
SHA-256 `61b5cc03b4fde416411b0d598053b17c9c8ff8dfbe2030af2fa1923e2ce3a88d`.
In the Linux amd64 Bookworm container the full suite passed all ten checks,
including bundled npm and Corepack CLI versions, native Canvas PNG/WebP and
sharp, a 320×180 PDF rendering, OCR, pixelmatch, and a Chromium page click.
The REPL extracted text, recognized “ZERO PREAMBLE MEDIA”, exercised OSD,
and reset successfully. The installed transcript verified session identity,
module roots across resets, native imports, image output and recovery. The
installed browser-client module also exported `setupBrowserRuntime` outside
the checkout. No user browser, registered host, desktop service, or Darwin
runtime was required. See the [MCP comparison](../../runtime/cua-node/contracts/2026-12-12.md).
