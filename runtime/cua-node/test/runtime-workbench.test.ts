import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { strict as assert } from "node:assert";
import { test } from "bun:test";
import { runtimeRoot, skipRuntime } from "./packaged-runtime.ts";
import { RuntimeManager } from "../src/host/runtime-manager.ts";
import {
  ACORN_LOADER_ACCEPTANCE_CODE,
  ACORN_LOADER_ACCEPTANCE_RESULT,
} from "./fixtures/acorn-loader-acceptance";

function checkBrowserPackage(): void {
  const manifest = JSON.parse(readFileSync(join(runtimeRoot, "manifest.json"), "utf8"));
  const component = manifest.components.browser_use;
  const browser = join(runtimeRoot, "lib/node_modules/@heliasar/browser-use");
  const pkg = JSON.parse(readFileSync(join(browser, "package.json"), "utf8"));
  assert.equal(pkg.name, "@heliasar/browser-use");
  assert.equal(pkg.name, component.package_name);
  assert.equal(pkg.version, component.package_version);
  assert.equal(join(browser, pkg.exports["."].import), join(runtimeRoot, component.entrypoint));
  assert.equal(join(browser, pkg.exports["."].types), join(runtimeRoot, component.declarations));
  assert.ok(existsSync(join(runtimeRoot, component.declarations)));
}

test.skipIf(skipRuntime)(
  "exact Node runtime imports PDF.js and preserves loader/package identity without a prelude",
  async () => {
    checkBrowserPackage();
    const manager = new RuntimeManager({
      nodePath: `${runtimeRoot}/bin/node`,
      runtimeRoot,
      env: { NODE_REPL_NODE_MODULE_DIRS: `${runtimeRoot}/lib/node_modules` },
    });
    try {
      const runtime = await manager.execute(
        "nodeRepl.write(JSON.stringify({version:nodeRepl.runtime.node.version,frozen:Object.isFrozen(nodeRepl.runtime),browser:nodeRepl.runtime.browser.executableKind,loaders:Object.keys(nodeRepl.loaders)}))",
        {
          requestId: 1,
          requestMeta: { session_id: "workbench", turn_id: "runtime" },
        },
      );
      assert.equal(runtime.ok, true, runtime.error ?? "runtime metadata failed");
      const runtimeEvidence = JSON.parse(runtime.output) as Record<string, unknown>;
      assert.equal(runtimeEvidence.version, "26.15.0");
      assert.equal(runtimeEvidence.frozen, true);
      assert.deepEqual(runtimeEvidence.loaders, [
        "acorn",
        "acornWalk",
        "canvas",
        "office",
        "pdfjs",
        "pixelmatch",
        "playwright",
        "sharp",
        "tesseract",
      ]);

      const ast = await manager.execute(
        ACORN_LOADER_ACCEPTANCE_CODE,
        {
          requestId: 2,
          requestMeta: { session_id: "workbench", turn_id: "ast" },
        },
      );
      assert.equal(ast.ok, true, ast.error ?? "Acorn workbench failed");
      assert.deepEqual(JSON.parse(ast.output), ACORN_LOADER_ACCEPTANCE_RESULT);

      const pdf = await manager.execute(
        "var pdfjsWorkbench=await nodeRepl.loaders.pdfjs(); nodeRepl.write(JSON.stringify({version:pdfjsWorkbench.version,domMatrix:typeof DOMMatrix,path2d:typeof Path2D,navigator:typeof navigator}))",
        {
          requestId: 3,
          requestMeta: { session_id: "workbench", turn_id: "pdf" },
        },
      );
      assert.equal(pdf.ok, true, pdf.error ?? "PDF.js direct import failed");
      assert.deepEqual(JSON.parse(pdf.output), {
        version: "6.5.438",
        domMatrix: "function",
        path2d: "function",
        navigator: "object",
      });

      const identity = await manager.execute(
        `const browserUse = await import("@heliasar/browser-use");
         const canvasLoader = await nodeRepl.loaders.canvas();
         const canvasImport = await import("@napi-rs/canvas");
         const officeLoader = await nodeRepl.loaders.office();
         const officeImport = await import("@heliasar/office-tools");
         const docxBuf = await officeLoader.renderOfficeBuffer({ format: "docx", markdown: "# Workbench\\n\\nHello Office." });
         const docxRead = await officeLoader.readOffice(docxBuf);
         nodeRepl.write(JSON.stringify({
           browser: typeof browserUse.setupBrowserRuntime,
           namespace: canvasLoader === canvasImport,
           constructor: canvasImport.DOMMatrix === DOMMatrix,
           office_namespace: officeLoader === officeImport,
           office_roundtrip: docxRead.format === "docx" && docxRead.markdown.includes("Hello Office."),
         }));`,
        {
          requestId: 4,
          requestMeta: { session_id: "workbench", turn_id: "identity" },
        },
      );
      assert.equal(identity.ok, true, identity.error ?? "Browser or Canvas identity failed");
      assert.deepEqual(JSON.parse(identity.output), {
        browser: "function",
        namespace: true,
        constructor: true,
        office_namespace: true,
        office_roundtrip: true,
      });
    } finally {
      await manager.close();
    }
  },
);
