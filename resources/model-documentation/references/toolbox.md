# Persistent Node toolbox

Files and binary data use standard Node APIs: `node:fs/promises`, `node:path`, `node:url`, `Buffer`, `ArrayBuffer`, typed arrays, `Blob`, streams, and `data:` URLs. Resolve and validate output paths explicitly; emit or report the exact written path.

Installed modules include Acorn 8.19.0 and Acorn Walk 8.3.5 for structural inspection of generated or minified JavaScript; fflate 0.8.4 for ZIP/DEFLATE and `@heliasar/office-tools` (`nodeRepl.loaders.office()`) for OOXML `.docx`/`.xlsx`/`.pptx` read/write and Markdown-to-`.pdf` export; Sharp 0.35.6 with Linux x64 libvips 1.3.5 for WebP/PNG/JPEG transforms; `@napi-rs/canvas` 1.2.1 for Canvas/Skia rendering; pixelmatch 8.0.0 for image comparison; PDF.js 6.5.438 with bundled fonts/cmaps for extraction and rendering; Tesseract.js 7.0.0 with bundled language data for OCR; and Playwright 1.66.0 using system Chrome-family browsers.

Prefer the pinned lazy loaders: `await nodeRepl.loaders.acorn()`,
`await nodeRepl.loaders.acornWalk()`, and `await nodeRepl.loaders.office()`.
Parse with an explicit `ecmaVersion` and `sourceType`, then use walkers such as
`walk.simple(...)`. These loaders do not repair malformed JavaScript or
transport-level quoting errors.

For Office documents, `var office = await nodeRepl.loaders.office()` exposes:
- `await office.readOffice(pathOrBytes, { format?, maxChars? })` — reads `.docx`, `.xlsx`, or `.pptx` (rejecting legacy binary `.doc`/`.xls`/`.ppt`) and returns `{ format, markdown, chars, truncated, ... }`, plus structured `paragraphs`/`tables` (DOCX), `sheets` (XLSX), or `slides` (PPTX).
- `await office.writeOffice(destPath, { format?, markdown?, data?, html?, css?, title?, pageFormat?, margin? })` — writes `.docx`, `.xlsx`, `.pptx`, or `.pdf` (Markdown/HTML rendered offline via Playwright and system Chromium).
- `await office.renderOfficeBuffer({ format, ... })` — generates a `Buffer` in memory without touching disk.

Standalone Playwright launches its own browser process and is distinct from `tab.playwright`, which operates on a Browser API tab already owned by the sky-cua scheduler.

Copy-safe examples are listed in `inventories/example-inventory.json` and stored under `examples/`.
