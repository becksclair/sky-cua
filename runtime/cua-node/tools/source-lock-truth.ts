import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

type JsonRecord = Record<string, unknown>;

export interface SourceTruthSnapshot {
  target: "linux-x64-glibc" | "darwin-arm64";
  canvasEvidence: JsonRecord;
  libvipsOffer: JsonRecord;
  runtimeLock: JsonRecord;
  nativeLock: JsonRecord;
  productionPackage: JsonRecord;
  productionPackageLock: JsonRecord;
  compliancePolicy: JsonRecord;
  complianceProvenance: JsonRecord;
  noticeInventory: JsonRecord;
  preparedImportsLock: JsonRecord;
  distSha256: string;
  distSizeBytes: number;
  sourceBuildSha256: string;
  sourceBuildSizeBytes: number;
  officeDistSha256: string;
  officeDistSizeBytes: number;
  officeSourceBuildSha256: string;
  officeSourceBuildSizeBytes: number;
  noticeSha256s: Record<string, string>;
}

const EXACT_PIN = /^(?:\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?|file:\S+\.tgz)$/;

const NOTICE_HASHES: Record<string, string> = {
  "notices/pdfjs-cmaps.LICENSE":
    "aa92ab5a472974865a96fd4a4e9c13bb41bf6fe1b309cb6b8da48bc9e19839a2",
  "notices/pdfjs-standard-fonts.LICENSE_FOXIT":
    "b578cdd2345840ada550bd12519533812320d5f1d21cf4c1c7e1b1b0a31c98b7",
  "notices/pdfjs-standard-fonts.LICENSE_LIBERATION":
    "93fed46019c38bbe566b479d22148e2e8a1e85ada614accb0211c37b2c61c19b",
  "notices/pixelmatch-8.0.0.LICENSE":
    "cfec0482fb785fe27e3b368a2d9e84bf7a61b275e83ec582bf288e98cd530bb0",
};

function record(value: unknown, label: string): JsonRecord {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(`${label} must be an object`);
  }
  return value as JsonRecord;
}

function records(value: unknown, label: string): JsonRecord[] {
  if (!Array.isArray(value)) throw new Error(`${label} must be an array`);
  return value.map((entry, index) => record(entry, `${label}[${index}]`));
}

function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

async function readJson(path: string): Promise<JsonRecord> {
  return record(JSON.parse(await readFile(path, "utf8")) as unknown, path);
}

function byField(entries: JsonRecord[], field: string, value: string): JsonRecord {
  const match = entries.find((entry) => entry[field] === value);
  if (match === undefined) throw new Error(`missing ${field}=${value}`);
  return match;
}

function stringArray(value: unknown): string[] {
  return Array.isArray(value) && value.every((entry) => typeof entry === "string")
    ? value
    : [];
}

function expectEqual(
  errors: string[],
  label: string,
  actual: unknown,
  expected: unknown,
): void {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    errors.push(
      `${label} drifted: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`,
    );
  }
}

export function validateSourceTruth(snapshot: SourceTruthSnapshot): string[] {
  const errors: string[] = [];
  const darwin = snapshot.target === "darwin-arm64";
  const canvasId = darwin ? "canvas-darwin-arm64" : "canvas-linux-x64-gnu";
  const libvipsId = darwin ? "sharp-libvips-darwin-arm64" : "sharp-libvips-linux-x64";
  const runtime = record(snapshot.runtimeLock.runtime, "runtime-lock.runtime");
  const runtimeSource = record(runtime.source, "runtime-lock.runtime.source");
  const runtimePackages = records(
    snapshot.runtimeLock.packages,
    "runtime-lock.packages",
  );
  const outputs = records(snapshot.runtimeLock.outputs, "runtime-lock.outputs");
  const nativeAssets = records(snapshot.nativeLock.assets, "native-assets.assets");
  const dependencies = record(
    snapshot.productionPackage.dependencies,
    "production/package.json dependencies",
  );
  const lockPackages = record(
    snapshot.productionPackageLock.packages,
    "production/package-lock.json packages",
  );
  const lockedRootDependencies = record(
    record(lockPackages[""], "package-lock root").dependencies,
    "package-lock root dependencies",
  );

  for (const name of new Set([
    ...Object.keys(dependencies),
    ...Object.keys(lockedRootDependencies),
  ])) {
    const pin = dependencies[name];
    expectEqual(errors, `production dependency ${name}`, pin, lockedRootDependencies[name]);
    if (typeof pin !== "string" || !EXACT_PIN.test(pin)) {
      errors.push(`production dependency ${name} is not an exact pin: ${JSON.stringify(pin)}`);
      continue;
    }
    const lockNode = lockPackages[`node_modules/${name}`];
    if (lockNode === undefined) {
      errors.push(`package-lock node ${name} missing`);
      continue;
    }
    const locked = record(lockNode, `package-lock ${name}`);
    if (!pin.startsWith("file:")) {
      expectEqual(
        errors,
        `package-lock node ${name} version`,
        locked.version,
        pin,
      );
    }
  }

  for (const [path, value] of Object.entries(lockPackages)) {
    if (!path) continue;
    const entry = record(value, path);
    if (entry.inBundle === true && path.startsWith("node_modules/npm/node_modules/")) continue;
    if (!/^sha512-[A-Za-z0-9+/]{86}==$/.test(String(entry.integrity)))
      errors.push(`package-lock ${path} requires SHA-512 integrity`);
    const name = path.slice("node_modules/".length);
    const asset = nativeAssets.find(item => item.destination === `lib/${path}`);
    const locked = name === "npm" || name === "corepack"
      ? record(snapshot.runtimeLock[name], name)
      : asset ?? runtimePackages.find(item => item.name === name);
    if (!locked) {
      errors.push(`runtime lock missing ${name}`);
      continue;
    }
    expectEqual(errors, `${name} version`, locked.version, entry.version);
    if (!asset) expectEqual(errors, `${name} integrity`, locked.integrity, entry.integrity);
    if (typeof entry.resolved === "string" && !entry.resolved.startsWith("file:")) {
      expectEqual(errors, `${name} tarball`, record(locked.source, name).uri, entry.resolved);
    }
  }
  expectEqual(errors, "Node engine", record(snapshot.runtimeLock.node, "Node").version,
    record(snapshot.productionPackage.engines, "engines").node);

  expectEqual(errors, "runtime-lock release_ready", snapshot.runtimeLock.release_ready, true);
  expectEqual(errors, "runtime-lock release_blockers", snapshot.runtimeLock.release_blockers, []);
  expectEqual(errors, "native-assets release_ready", snapshot.nativeLock.release_ready, true);
  expectEqual(errors, "native-assets release_blockers", snapshot.nativeLock.release_blockers, []);
  const pins = record(snapshot.productionPackage["x-cua-node-pinned-versions"], "production pins");
  expectEqual(errors, "production target", pins.target, snapshot.target);
  expectEqual(errors, "runtime target", snapshot.runtimeLock.target, snapshot.target);
  expectEqual(errors, "native target", snapshot.nativeLock.target, snapshot.target);
  const expectedPlatform = darwin
    ? { os: "darwin", arch: "arm64", libc: null, glibc_max_required: null }
    : { os: "linux", arch: "x64", libc: "glibc", glibc_max_required: "2.28" };
  expectEqual(errors, "runtime platform", runtime.platform, expectedPlatform);
  for (const output of outputs) {
    expectEqual(errors, `output ${String(output.name)} platform`, output.platform, expectedPlatform);
  }
  for (const pkg of runtimePackages) {
    expectEqual(errors, `package ${String(pkg.name)} platform`, pkg.platform, expectedPlatform);
  }
  const launcherOutput = byField(outputs, "name", "node_repl");
  const launcherSource = record(launcherOutput.source, "node_repl source");
  const launcherAudit = record(launcherOutput.native_dependency_audit, "node_repl audit");
  const launcherFiles = records(launcherOutput.native_files, "node_repl native_files");
  expectEqual(
    errors,
    "node_repl source URI",
    launcherSource.uri,
    darwin ? "runtime/cua-node/native/node_repl_darwin.c" : "runtime/cua-node/native/node_repl.c",
  );
  expectEqual(
    errors,
    "node_repl ABI",
    launcherAudit.abi,
    darwin
      ? { format: "mach-o", class: "Mach-O64", machine: "arm64" }
      : { format: "elf", class: "ELF64", machine: "x86-64" },
  );
  expectEqual(
    errors,
    "node_repl native file format",
    launcherFiles.map((file) => file.format),
    [darwin ? "mach-o-executable" : "elf-executable"],
  );

  expectEqual(errors, "canonical dist SHA-256", runtime.sha256, snapshot.distSha256);
  expectEqual(errors, "canonical dist size", runtime.size_bytes, snapshot.distSizeBytes);
  expectEqual(
    errors,
    "source-built dist SHA-256",
    snapshot.sourceBuildSha256,
    snapshot.distSha256,
  );
  expectEqual(
    errors,
    "source-built dist size",
    snapshot.sourceBuildSizeBytes,
    snapshot.distSizeBytes,
  );
  expectEqual(errors, "runtime source URI", runtimeSource.uri, "runtime/cua-node/dist/cli.js");
  const provenance = typeof runtimeSource.provenance === "string" ? runtimeSource.provenance : "";
  if (!provenance.includes("sky-cua") || provenance.includes("codex-desktop")) {
    errors.push(`runtime provenance is not canonical sky-cua ownership: ${provenance}`);
  }
  const hostOutput = byField(outputs, "name", "node_repl-host-kernel");
  expectEqual(errors, "host output SHA-256", hostOutput.sha256, snapshot.distSha256);
  expectEqual(errors, "host output size", hostOutput.size_bytes, snapshot.distSizeBytes);
  expectEqual(
    errors,
    "source-built office-tools SHA-256",
    snapshot.officeSourceBuildSha256,
    snapshot.officeDistSha256,
  );
  expectEqual(
    errors,
    "source-built office-tools size",
    snapshot.officeSourceBuildSizeBytes,
    snapshot.officeDistSizeBytes,
  );
  const officePackage = byField(runtimePackages, "name", "@heliasar/office-tools");
  const officeSource = record(officePackage.source, "@heliasar/office-tools source");
  expectEqual(
    errors,
    "office-tools source URI",
    officeSource.uri,
    "runtime/cua-node/dist/office-tools.mjs",
  );
  const officePackageJsonBytes = Buffer.from(
    `${JSON.stringify(
      {
        engines: { node: record(snapshot.runtimeLock.node, "Node").version },
        exports: { ".": { import: "./index.mjs" } },
        name: "@heliasar/office-tools",
        private: true,
        type: "module",
        version: officePackage.version,
      },
      null,
      2,
    )}\n`,
    "utf8",
  );
  const officeTreeManifest = [
    {
      path: "index.mjs",
      sha256: snapshot.officeDistSha256,
      size_bytes: snapshot.officeDistSizeBytes,
    },
    {
      path: "package.json",
      sha256: sha256(officePackageJsonBytes),
      size_bytes: officePackageJsonBytes.byteLength,
    },
  ];
  const expectedOfficeTreeSha = sha256(
    Buffer.from(`${JSON.stringify(officeTreeManifest, null, 2)}\n`, "utf8"),
  );
  expectEqual(errors, "office-tools tree SHA-256", officePackage.sha256, expectedOfficeTreeSha);
  expectEqual(
    errors,
    "office-tools tree size",
    officePackage.size_bytes,
    snapshot.officeDistSizeBytes + officePackageJsonBytes.byteLength,
  );

  const preparedImports = records(
    snapshot.preparedImportsLock.packages,
    "prepared-imports.lock.packages",
  );
  expectEqual(errors, "prepared-imports schema_version", snapshot.preparedImportsLock.schema_version, 1);
  for (const prepared of preparedImports) {
    const name = String(prepared.name);
    const assembled = record(prepared.assembled_tree, `${name} assembled_tree`);
    const destination = `lib/node_modules/${name}`;
    if (prepared.native_asset === true) {
      const asset = byField(nativeAssets, "destination", destination);
      expectEqual(errors, `${name} native version`, asset.version, prepared.version);
      expectEqual(errors, `${name} native tree SHA-256`, asset.sha256, assembled.sha256);
      expectEqual(errors, `${name} native tree size`, asset.size_bytes, assembled.size_bytes);
    } else {
      const runtimePackage = byField(runtimePackages, "name", name);
      const license = record(runtimePackage.license, `${name} license`);
      expectEqual(errors, `${name} version`, runtimePackage.version, prepared.version);
      expectEqual(errors, `${name} integrity`, runtimePackage.integrity, prepared.integrity);
      expectEqual(errors, `${name} tree SHA-256`, runtimePackage.sha256, assembled.sha256);
      expectEqual(errors, `${name} tree size`, runtimePackage.size_bytes, assembled.size_bytes);
      expectEqual(errors, `${name} license`, license.expression, prepared.license);
      expectEqual(errors, `${name} notice path`, stringArray(license.notice_files), [
        `${destination}/LICENSE`,
      ]);
    }
    if (dependencies[name] !== undefined) {
      expectEqual(errors, `production pin ${name}`, dependencies[name], prepared.version);
    }
    const lockNode = lockPackages[`node_modules/${name}`];
    if (lockNode !== undefined) {
      const packageLock = record(lockNode, `package-lock ${name}`);
      expectEqual(errors, `package-lock ${name} license`, packageLock.license, prepared.license);
      expectEqual(errors, `package-lock ${name} integrity`, packageLock.integrity, prepared.integrity);
    }
  }

  const pixelmatch = byField(runtimePackages, "name", "pixelmatch");
  const pixelmatchLicense = record(pixelmatch.license, "pixelmatch license");
  expectEqual(errors, "pixelmatch version", pixelmatch.version, "8.0.0");
  expectEqual(
    errors,
    "pixelmatch integrity",
    pixelmatch.integrity,
    "sha512-cIqOLfh5k52us715qf3B3+kTOxZv+WDv77HN7xokLScYQGYQHi4m/ynoDIPpvF2LvCyUJGyvzY64i0QCXtzu1g==",
  );
  expectEqual(errors, "pixelmatch tree SHA-256", pixelmatch.sha256, "1100d08a35a8e4c22a7170650e3b285003726ed78c9e0534e2eeba37fa608bcd");
  expectEqual(errors, "pixelmatch tree size", pixelmatch.size_bytes, 36_795);
  expectEqual(errors, "pixelmatch license", pixelmatchLicense.expression, "ISC");
  expectEqual(
    errors,
    "pixelmatch notice path",
    stringArray(pixelmatchLicense.notice_files),
    ["lib/node_modules/pixelmatch/LICENSE"],
  );
  const pixelmatchPackageLock = record(
    lockPackages["node_modules/pixelmatch"],
    "package-lock pixelmatch",
  );
  expectEqual(errors, "package-lock pixelmatch version", pixelmatchPackageLock.version, "8.0.0");
  expectEqual(errors, "package-lock pixelmatch license", pixelmatchPackageLock.license, "ISC");
  expectEqual(errors, "package-lock pixelmatch integrity", pixelmatchPackageLock.integrity, pixelmatch.integrity);

  const canvas = byField(runtimePackages, "name", "@napi-rs/canvas");
  const canvasLicense = record(canvas.license, "Canvas package license");
  expectEqual(errors, "Canvas declared license", canvasLicense.expression, "MIT");
  expectEqual(
    errors,
    "Canvas package notice paths",
    stringArray(canvasLicense.notice_files),
    [
      "lib/node_modules/@napi-rs/canvas/LICENSE",
      "licenses/notices/canvas-1.2.1.NOTICE.md",
    ],
  );
  const canvasNative = byField(nativeAssets, "id", canvasId);
  const vips = byField(nativeAssets, "id", libvipsId);
  const vipsArtifact = record(snapshot.libvipsOffer.artifact, "libvips artifact");
  for (const [asset, evidence, nativeHash, integrity] of [
    [canvasNative, snapshot.canvasEvidence, snapshot.canvasEvidence.native_sha256, snapshot.canvasEvidence.sha512],
    [vips, snapshot.libvipsOffer, vipsArtifact.native_library_sha256, vipsArtifact.npm_sha512],
  ] as const) {
    expectEqual(errors, "native component", evidence.component_id, asset.id);
    const files = records(asset.native_files, "native files");
    expectEqual(errors, `${asset.id} binary digest`, files.map(file => file.sha256), [nativeHash]);
    const entry = record(lockPackages[String(asset.destination).slice(4)], "native package");
    expectEqual(errors, `${asset.id} npm digest`, entry.integrity, "sha512-" + Buffer.from(String(integrity), "hex").toString("base64"));
  }
  const canvasNativeLicense = record(canvasNative.license, "Canvas native license");
  expectEqual(errors, "Canvas native license", canvasNativeLicense.expression, "MIT");
  expectEqual(
    errors,
    "Canvas native notice paths",
    stringArray(canvasNativeLicense.notice_files),
    [
      "lib/node_modules/@napi-rs/canvas/LICENSE",
      "licenses/notices/canvas-1.2.1-NATIVE-NOTICES.md",
      "licenses/notices/canvas-1.2.1-RUST-NOTICES.md",
      "licenses/notices/canvas-1.2.1.NOTICE.md",
    ],
  );

  const cMaps = byField(nativeAssets, "id", "pdfjs-cmaps");
  const cMapsLicense = record(cMaps.license, "PDF.js CMaps license");
  expectEqual(errors, "PDF.js CMaps license", cMapsLicense.expression, "BSD-3-Clause");
  expectEqual(
    errors,
    "PDF.js CMaps notice path",
    stringArray(cMapsLicense.notice_files),
    ["share/pdfjs/cmaps/LICENSE"],
  );
  const fonts = byField(nativeAssets, "id", "pdfjs-standard-fonts");
  const fontsLicense = record(fonts.license, "PDF.js standard fonts license");
  expectEqual(
    errors,
    "PDF.js standard fonts license",
    fontsLicense.expression,
    "BSD-3-Clause AND OFL-1.1",
  );
  expectEqual(
    errors,
    "PDF.js standard fonts notice paths",
    stringArray(fontsLicense.notice_files),
    [
      "share/pdfjs/standard_fonts/LICENSE_FOXIT",
      "share/pdfjs/standard_fonts/LICENSE_LIBERATION",
    ],
  );

  const policyComponents = records(
    snapshot.compliancePolicy.components,
    "compliance policy components",
  );
  const provenanceRecords = records(
    snapshot.complianceProvenance.records,
    "compliance provenance records",
  );
  const noticeEntries = records(
    snapshot.noticeInventory.entries,
    "compliance notice entries",
  );
  const policyExpectations = [
    ["pdfjs-cmaps", "BSD-3-Clause", cMaps.sha256],
    ["pdfjs-standard-fonts", "BSD-3-Clause AND OFL-1.1", fonts.sha256],
    ...(darwin ? [] : [
      ["canvas", "MIT", canvas.sha256],
      [
        "canvas-linux-x64-gnu",
        "MIT",
        "65caadd0e26522d3672ad3c1d8fbdc1f30bd117f1ac97086740b01f6bc695188",
      ],
    ] as const),
    ["pixelmatch", "ISC", pixelmatch.sha256],
  ] as const;
  for (const [id, licenseExpression, digest] of policyExpectations) {
    const component = byField(policyComponents, "id", id);
    const componentLicense = record(component.license, `${id} policy license`);
    const componentSource = record(component.source, `${id} policy source`);
    expectEqual(errors, `${id} policy license`, componentLicense.spdx_expression, licenseExpression);
    expectEqual(
      errors,
      `${id} policy provenance status`,
      componentSource.provenance_status,
      "artifact-provenance-resolved",
    );
    const componentProvenance = byField(provenanceRecords, "component_id", id);
    expectEqual(errors, `${id} provenance resolved`, componentProvenance.resolved, true);
    expectEqual(errors, `${id} provenance status`, componentProvenance.status, "cleared");
    expectEqual(errors, `${id} provenance SHA-256`, componentProvenance.artifact_sha256, digest);
  }

  for (const [path, expectedHash] of Object.entries(NOTICE_HASHES)) {
    expectEqual(errors, `${path} SHA-256`, snapshot.noticeSha256s[path], expectedHash);
  }
  const noticeExpectations: Record<string, string> = {
    "pdfjs-cmaps-notice": "notices/pdfjs-cmaps.LICENSE",
    "pdfjs-fonts-foxit": "notices/pdfjs-standard-fonts.LICENSE_FOXIT",
    "pdfjs-fonts-liberation": "notices/pdfjs-standard-fonts.LICENSE_LIBERATION",
    "pixelmatch-license": "notices/pixelmatch-8.0.0.LICENSE",
  };
  for (const [id, path] of Object.entries(noticeExpectations)) {
    const entry = byField(noticeEntries, "id", id);
    expectEqual(errors, `${id} collection status`, entry.status, "collected");
    expectEqual(errors, `${id} path`, entry.planned_path, path);
  }

  return errors;
}

export async function loadSourceTruthSnapshot(
  runtimeRoot = dirname(import.meta.dir),
  target: SourceTruthSnapshot["target"] = "linux-x64-glibc",
): Promise<SourceTruthSnapshot> {
  const inputs = target === "darwin-arm64" ? join(runtimeRoot, target) : runtimeRoot;
  const distPath = join(runtimeRoot, "dist/cli.js");
  const distBytes = await readFile(distPath);
  const officeDistPath = join(runtimeRoot, "dist/office-tools.mjs");
  const officeDistBytes = await readFile(officeDistPath);
  const temporaryRoot = await mkdtemp(join(tmpdir(), "cua-node-source-build-"));
  let sourceBuildBytes: Uint8Array;
  let officeSourceBuildBytes: Uint8Array;
  try {
    const result = await Bun.build({
      entrypoints: [join(runtimeRoot, "src/cli.ts")],
      outdir: temporaryRoot,
      target: "node",
    });
    if (!result.success) {
      throw new Error(`canonical source build failed: ${result.logs.join("\n")}`);
    }
    sourceBuildBytes = await readFile(join(temporaryRoot, "cli.js"));

    const officeResult = await Bun.build({
      entrypoints: [join(runtimeRoot, "src/office/index.ts")],
      outdir: temporaryRoot,
      naming: "office-tools.mjs",
      target: "node",
      external: ["fflate", "fflate/browser", "playwright"],
    });
    if (!officeResult.success) {
      throw new Error(`canonical office-tools build failed: ${officeResult.logs.join("\n")}`);
    }
    officeSourceBuildBytes = await readFile(join(temporaryRoot, "office-tools.mjs"));
  } finally {
    await rm(temporaryRoot, { recursive: true, force: true });
  }
  const complianceRoot = join(runtimeRoot, "compliance");
  const noticeSha256s: Record<string, string> = {};
  for (const path of Object.keys(NOTICE_HASHES)) {
    noticeSha256s[path] = sha256(await readFile(join(complianceRoot, path)));
  }
  return {
    target,
    canvasEvidence: await readJson(join(inputs, "compliance/canvas-1.2.1-evidence.json")),
    libvipsOffer: await readJson(join(inputs, "compliance/sharp-libvips-1.3.5-source-offer.json")),
    runtimeLock: await readJson(join(inputs, "runtime-lock.json")),
    nativeLock: await readJson(join(inputs, "native-assets.lock.json")),
    productionPackage: await readJson(join(inputs, "production/package.json")),
    productionPackageLock: await readJson(
      join(inputs, "production/package-lock.json"),
    ),
    compliancePolicy: await readJson(join(complianceRoot, "policy.json")),
    complianceProvenance: await readJson(join(complianceRoot, "provenance.json")),
    noticeInventory: await readJson(join(inputs, "compliance/notice-inventory.json")),
    preparedImportsLock: await readJson(join(inputs, "prepared-imports.lock.json")),
    distSha256: sha256(distBytes),
    distSizeBytes: (await stat(distPath)).size,
    sourceBuildSha256: sha256(sourceBuildBytes),
    sourceBuildSizeBytes: sourceBuildBytes.byteLength,
    officeDistSha256: sha256(officeDistBytes),
    officeDistSizeBytes: (await stat(officeDistPath)).size,
    officeSourceBuildSha256: sha256(officeSourceBuildBytes),
    officeSourceBuildSizeBytes: officeSourceBuildBytes.byteLength,
    noticeSha256s,
  };
}

export async function assertSourceLocksTruthful(
  runtimeRoot?: string,
): Promise<void> {
  const errors = validateSourceTruth(await loadSourceTruthSnapshot(runtimeRoot));
  if (errors.length > 0) throw new Error(errors.join("\n"));
}
