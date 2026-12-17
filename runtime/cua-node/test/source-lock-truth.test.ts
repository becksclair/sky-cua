import { strict as assert } from "node:assert";
import { join } from "node:path";
import { inspectCuaNodeLock } from "../tools/verifier/lock-inspection.ts";

import { test } from "bun:test";

import {
  loadSourceTruthSnapshot,
  validateSourceTruth,
  type SourceTruthSnapshot,
} from "../tools/source-lock-truth.ts";

function clone(snapshot: SourceTruthSnapshot): SourceTruthSnapshot {
  return structuredClone(snapshot);
}

test("source locks match the canonical first-party build, dependencies, and licenses", async () => {
  const snapshot = await loadSourceTruthSnapshot();
  assert.deepEqual(validateSourceTruth(snapshot), []);
});

test("Darwin locks bind arm64 native files to their own npm and source evidence", async () => {
  const snapshot = await loadSourceTruthSnapshot(undefined, "darwin-arm64");
  assert.deepEqual(validateSourceTruth(snapshot), []);
  snapshot.canvasEvidence.native_sha256 = "0".repeat(64);
  assert.ok(validateSourceTruth(snapshot).some(error => error.includes("canvas-darwin-arm64 binary digest")));
});

test("source lock truth rejects stale built output", async () => {
  const snapshot = clone(await loadSourceTruthSnapshot());
  snapshot.sourceBuildSha256 = "0".repeat(64);
  assert.ok(
    validateSourceTruth(snapshot).some((error) =>
      error.startsWith("source-built dist SHA-256 drifted:"),
    ),
  );
});

test("source lock truth rejects dependency drift", async () => {
  const snapshot = clone(await loadSourceTruthSnapshot());
  const dependencies = snapshot.productionPackage.dependencies as Record<
    string,
    unknown
  >;
  dependencies.pixelmatch = "7.0.0";
  assert.ok(
    validateSourceTruth(snapshot).some((error) =>
      error.startsWith("production dependency pixelmatch drifted:"),
    ),
  );
});

test("source lock truth rejects range pins and package-lock node drift", async () => {
  const snapshot = clone(await loadSourceTruthSnapshot());
  const dependencies = snapshot.productionPackage.dependencies as Record<string, unknown>;
  const lockPackages = snapshot.productionPackageLock.packages as Record<
    string,
    Record<string, unknown>
  >;
  const lockRoot = lockPackages[""]?.dependencies as Record<string, unknown>;
  dependencies.sharp = "^0.35.6";
  lockRoot.sharp = "^0.35.6";
  const acornNode = lockPackages["node_modules/acorn"];
  assert.ok(acornNode);
  acornNode.version = "0.0.0-drift";
  const errors = validateSourceTruth(snapshot);
  assert.ok(errors.some((error) => error.startsWith("production dependency sharp is not an exact pin:")));
  assert.ok(errors.some((error) => error.startsWith("package-lock node acorn version drifted:")));
});

test("source lock truth rejects license and notice drift", async () => {
  const snapshot = clone(await loadSourceTruthSnapshot());
  const assets = snapshot.nativeLock.assets as Array<Record<string, unknown>>;
  const cMaps = assets.find((asset) => asset.id === "pdfjs-cmaps");
  assert.ok(cMaps);
  (cMaps.license as Record<string, unknown>).expression = "Apache-2.0";
  snapshot.noticeSha256s["notices/pdfjs-cmaps.LICENSE"] = "0".repeat(64);
  const errors = validateSourceTruth(snapshot);
  assert.ok(errors.some((error) => error.startsWith("PDF.js CMaps license drifted:")));
  assert.ok(
    errors.some((error) =>
      error.startsWith("notices/pdfjs-cmaps.LICENSE SHA-256 drifted:"),
    ),
  );
});

test("source locks fail closed for absent direct pins and unsigned transitives", async () => {
  const snapshot = clone(await loadSourceTruthSnapshot());
  const packages = snapshot.productionPackageLock.packages as Record<string, Record<string, unknown>>;
  delete packages["node_modules/playwright"];
  delete packages["node_modules/node-fetch"]!.integrity;
  const errors = validateSourceTruth(snapshot);
  assert.ok(errors.includes("package-lock node playwright missing"));
  assert.ok(errors.includes("package-lock node_modules/node-fetch requires SHA-512 integrity"));
});

test("Darwin verifier rejects a Linux lock even with an otherwise valid schema", () => {
  const linux = join(import.meta.dir, "../runtime-lock.json");
  const darwin = join(import.meta.dir, "../darwin-arm64/runtime-lock.json");
  assert.equal(inspectCuaNodeLock(linux, "darwin-arm64").status, "failed");
  assert.equal(inspectCuaNodeLock(darwin, "darwin-arm64").status, "passed");
  assert.equal(inspectCuaNodeLock(darwin, "linux-x64-glibc").status, "failed");
});

test("source lock truth rejects cross-platform drift in runtime, outputs, and packages", async () => {
  const snapshot = clone(await loadSourceTruthSnapshot());
  const darwinPlatform = { os: "darwin", arch: "arm64", libc: null, glibc_max_required: null };
  (snapshot.runtimeLock.runtime as Record<string, unknown>).platform = darwinPlatform;
  const outputs = snapshot.runtimeLock.outputs as Array<Record<string, unknown>>;
  const launcher = outputs.find((item) => item.name === "node_repl");
  assert.ok(launcher);
  (launcher.source as Record<string, unknown>).uri = "runtime/cua-node/native/node_repl_darwin.c";
  const packages = snapshot.runtimeLock.packages as Array<Record<string, unknown>>;
  const officePkg = packages.find((item) => item.name === "@heliasar/office-tools");
  assert.ok(officePkg);
  officePkg.platform = darwinPlatform;

  const errors = validateSourceTruth(snapshot);
  assert.ok(errors.some((error) => error.startsWith("runtime platform drifted:")));
  assert.ok(errors.some((error) => error.startsWith("node_repl source URI drifted:")));
  assert.ok(
    errors.some((error) => error.startsWith("package @heliasar/office-tools platform drifted:")),
  );
});
