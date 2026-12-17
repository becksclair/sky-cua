import { readFile } from "node:fs/promises";
import { join } from "node:path";

import { strict as assert } from "node:assert";
import { test } from "bun:test";

import {
  createArtifacts,
  inputs,
  renderJson,
  type CompliancePolicy,
  type Disposition,
} from "./generate.ts";
import { productionPin as pin } from "../production/production-pins.ts";

const complianceRoot = import.meta.dir;
const libvipsSourceOffer = `sharp-libvips-${pin("@img/sharp-libvips-linux-x64")}-source-offer.json`;

const expectedComponents = new Map<
  string,
  { version: string; disposition: Disposition }
>([
  ["acorn", { version: pin("acorn"), disposition: "routine-notice-clearance" }],
  ["acorn-walk", { version: pin("acorn-walk"), disposition: "routine-notice-clearance" }],
  ["fflate", { version: pin("fflate"), disposition: "routine-notice-clearance" }],
  ["ajv", { version: "8.20.0", disposition: "routine-notice-clearance" }],
  ["fast-deep-equal", { version: "3.1.3", disposition: "routine-notice-clearance" }],
  ["fast-uri", { version: "3.1.9", disposition: "routine-notice-clearance" }],
  ["json-schema-traverse", { version: "1.0.0", disposition: "routine-notice-clearance" }],
  ["smol-toml", { version: "1.9.1", disposition: "routine-notice-clearance" }],
  ["node-runtime", { version: "26.15.0", disposition: "routine-notice-clearance" }],
  ["npm", { version: "12.2.3", disposition: "routine-notice-clearance" }],
  ["corepack", { version: "0.37.0", disposition: "routine-notice-clearance" }],
  ["playwright", { version: pin("playwright"), disposition: "routine-notice-clearance" }],
  ["playwright-core", { version: pin("playwright-core"), disposition: "routine-notice-clearance" }],
  ["pdfjs-dist", { version: pin("pdfjs-dist"), disposition: "routine-notice-clearance" }],
  ["pdfjs-cmaps", { version: pin("pdfjs-dist"), disposition: "routine-notice-clearance" }],
  [
    "pdfjs-standard-fonts",
    { version: pin("pdfjs-dist"), disposition: "routine-notice-clearance" },
  ],
  ["tesseract-js", { version: pin("tesseract.js"), disposition: "routine-notice-clearance" }],
  ["tesseract-js-core", { version: pin("tesseract.js-core"), disposition: "routine-notice-clearance" }],
  ["tessdata-eng", { version: "eng", disposition: "routine-notice-clearance" }],
  ["tessdata-osd", { version: "osd", disposition: "routine-notice-clearance" }],
  ["sharp", { version: pin("sharp"), disposition: "routine-notice-clearance" }],
  [
    "sharp-linux-x64-addon",
    { version: pin("@img/sharp-linux-x64"), disposition: "routine-notice-clearance" },
  ],
  [
    "sharp-libvips-linux-x64",
    { version: pin("@img/sharp-libvips-linux-x64"), disposition: "routine-notice-clearance" },
  ],
  ["canvas", { version: pin("@napi-rs/canvas"), disposition: "routine-notice-clearance" }],
  [
    "canvas-linux-x64-gnu",
    { version: pin("@napi-rs/canvas-linux-x64-gnu"), disposition: "routine-notice-clearance" },
  ],
  ["pixelmatch", { version: pin("pixelmatch"), disposition: "routine-notice-clearance" }],
  ["sky-cua", { version: "0.1.0", disposition: "routine-notice-clearance" }],
]);

const expectedGates = new Map<
  string,
  { type: "provenance-only" | "unresolved-evidence"; evidence: string[] }
>();

function sorted(values: string[]): string[] {
  return values.slice().sort((left, right) => left.localeCompare(right));
}

test("every planned component has the settled disposition and provenance record", () => {
  const policy = inputs.policy;
  assert.equal(policy.release_status, "clear");
  assert.deepEqual(
    new Set(policy.components.map((component) => component.id)),
    new Set(expectedComponents.keys()),
  );
  assert.equal(policy.components.length, expectedComponents.size);

  const dispositionIds = new Set(
    policy.dispositions.map((disposition) => disposition.id),
  );
  const provenanceByComponent = new Map(
    inputs.provenance.records.map((record) => [record.component_id, record]),
  );
  const noticeIds = new Set(inputs.notices.entries.map((entry) => entry.id));
  assert.equal(provenanceByComponent.size, expectedComponents.size);

  for (const component of policy.components) {
    const expected = expectedComponents.get(component.id);
    assert.ok(expected, `unexpected or unplanned component: ${component.id}`);
    assert.ok(
      dispositionIds.has(component.disposition),
      `missing disposition policy: ${component.disposition}`,
    );
    assert.equal(component.version, expected.version);
    assert.equal(component.disposition, expected.disposition);
    assert.ok(
      component.notice_ids.length > 0,
      `${component.id} has no notice inventory reference`,
    );
    for (const noticeId of component.notice_ids) {
      assert.ok(
        noticeIds.has(noticeId),
        `${component.id} references missing notice ${noticeId}`,
      );
    }
    const provenance = provenanceByComponent.get(component.id);
    assert.ok(provenance, `missing provenance record for ${component.id}`);
    assert.equal(provenance.source_uri, component.source.uri);
    assert.equal(provenance.expected_platform, "linux-x64-glibc");
    if (component.source.provenance_status === "artifact-provenance-resolved") {
      assert.ok(
        provenance.status === "artifact-resolved" || provenance.status === "cleared",
      );
      assert.equal(provenance.resolved, true);
    }
    if (component.disposition === "routine-notice-clearance") {
      assert.deepEqual(component.blocking_gate_ids, []);
      assert.ok(
        provenance.status === "planned" ||
          provenance.status === "artifact-resolved" ||
          provenance.status === "cleared",
      );
    } else {
      assert.ok(
        component.blocking_gate_ids.length > 0,
        `${component.id} has no blocking gate`,
      );
      assert.notEqual(provenance.status, "planned");
    }
  }
});

test("all release-compliance gates are closed", () => {
  const policy = inputs.policy;
  assert.deepEqual(
    new Set(policy.blocking_gates.map((gate) => gate.id)),
    new Set(expectedGates.keys()),
  );
  assert.equal(policy.blocking_gates.length, expectedGates.size);
  const componentIds = new Set(policy.components.map((component) => component.id));

  for (const gate of policy.blocking_gates) {
    const expected = expectedGates.get(gate.id);
    assert.ok(expected, `unexpected gate ${gate.id}`);
    assert.equal(gate.status, "open");
    assert.equal(gate.blocking, true);
    assert.equal(gate.type, expected.type);
    assert.deepEqual(
      sorted(gate.required_evidence.map((evidence) => evidence.id)),
      sorted(expected.evidence),
    );
    assert.ok(
      gate.required_evidence.every((evidence) => evidence.status === "missing"),
    );
    assert.ok(gate.component_ids.every((componentId) => componentIds.has(componentId)));
    assert.ok(gate.acceptance.length > 0);
    for (const componentId of gate.component_ids) {
      const component = policy.components.find(
        (candidate) => candidate.id === componentId,
      );
      assert.ok(component);
      assert.ok(component.blocking_gate_ids.includes(gate.id));
    }
  }
});

test("system browser is external and excluded from distribution SBOM components", () => {
  const policy = inputs.policy;
  assert.equal(policy.external_requirements.length, 1);
  const requirement = policy.external_requirements[0];
  assert.ok(requirement);
  assert.equal(requirement.id, "system-browser");
  assert.equal(requirement.redistribution, "not-redistributed");
  assert.equal(requirement.sbom_distribution_component, false);
  assert.equal(
    policy.components.some(
      (component) => component.kind === "browser" || component.kind === "codec",
    ),
    false,
  );

  const artifacts = createArtifacts();
  assert.equal(
    artifacts.cyclonedx.components.some((component) =>
      component.name.includes("Chromium"),
    ),
    false,
  );
  assert.equal(
    artifacts.spdx.packages.some((component) => component.name.includes("Chromium")),
    false,
  );
});

test("resolved Node, sharp-libvips, and Canvas artifact evidence is exact", () => {
  const provenanceByComponent = new Map(
    inputs.provenance.records.map((record) => [record.component_id, record]),
  );
  const node = provenanceByComponent.get("node-runtime");
  assert.ok(node);
  assert.equal(node.status, "artifact-resolved");
  assert.equal(node.resolved, true);
  assert.equal(
    node.artifact_sha256,
    "8cca2e7a67e8e7d21ba7929638b18c5ad1c77a3229c1105b687dd1522b7c3fc6",
  );

  const sharpLibvips = provenanceByComponent.get("sharp-libvips-linux-x64");
  assert.ok(sharpLibvips);
  assert.equal(sharpLibvips.status, "cleared");
  assert.equal(sharpLibvips.resolved, true);
  assert.equal(
    sharpLibvips.artifact_sha256,
    "b0c697d2c03b0da57649e2243be4b2a42c7f35a28c7fc97dfda94b22c26869cc",
  );
  assert.equal(
    sharpLibvips.artifact_sha512,
    "dd5183b1118519589dcfa00878b598c4d968eb2662cd5904af43b77607b1eabb0d1ed0a6ea38088fa6ec7927ce6a69fc36afc7730e8967d4f14d3e404a3cbe4a",
  );
  assert.equal(
    sharpLibvips.slsa_source_commit,
    "2f980c03e4bdb18da89c4761bfd9828d6b4dd158",
  );

  const canvas = provenanceByComponent.get("canvas-linux-x64-gnu");
  assert.ok(canvas);
  assert.equal(canvas.status, "cleared");
  assert.equal(canvas.resolved, true);
  assert.equal(
    canvas.artifact_sha256,
    "65caadd0e26522d3672ad3c1d8fbdc1f30bd117f1ac97086740b01f6bc695188",
  );
  assert.equal(canvas.native_addon_sha256, canvas.artifact_sha256);
  assert.equal(canvas.artifact_sha512, "d7fef2f18c79f3d3dc404f17baf73464b47012c8c0d45a277d5f995944b8b3ea7023a01ae62f951d4840bfea51d7af7603e9888ee687e45a47f3df8214ad0d9e");
  assert.equal(canvas.slsa_source_commit, "040880ce4d72e7353319657d816536878fd478f8");
  assert.equal(
    canvas.skia_submodule_commit,
    "37e919d8669ebe4a8912dcef03db14b9b55f70c7",
  );

  const artifacts = createArtifacts();
  const canvasCdx = artifacts.cyclonedx.components.find(
    (component) => component.name === "@napi-rs/canvas Linux x64 gnu native addon",
  );
  assert.ok(canvasCdx);
  assert.deepEqual(canvasCdx.hashes, [
    { alg: "SHA-256", content: canvas.artifact_sha256 },
    { alg: "SHA-512", content: canvas.artifact_sha512 },
  ]);
  const canvasSpdx = artifacts.spdx.packages.find(
    (packageRecord) => packageRecord.name === canvasCdx.name,
  );
  assert.ok(canvasSpdx);
  assert.deepEqual(canvasSpdx.checksums, [
    { algorithm: "SHA256", checksumValue: canvas.artifact_sha256 },
    { algorithm: "SHA512", checksumValue: canvas.artifact_sha512 },
  ]);
});

test("PDF data, Canvas package, and pixelmatch licenses match shipped bytes", async () => {
  const policyById = new Map(
    inputs.policy.components.map((component) => [component.id, component]),
  );
  const provenanceById = new Map(
    inputs.provenance.records.map((record) => [record.component_id, record]),
  );
  const expected = new Map([
    [
      "acorn",
      {
        license: "MIT",
        sha256: "838d0d6330ffdcf8bd15c3d31af77100f12a69535342256657a5c4fd7aef3118",
      },
    ],
    [
      "acorn-walk",
      {
        license: "MIT",
        sha256: "cd968876dd2797441c7c6de59eaa867e2d804e490e4e6c6e5d9be3d247ea6b0f",
      },
    ],
    [
      "fflate",
      {
        license: "MIT",
        sha256: "5c5bc819227ed4321c6d142ea1ef12963889b74d038d3e457dcac515096ce696",
      },
    ],
    [
      "pdfjs-cmaps",
      {
        license: "BSD-3-Clause",
        sha256: "78c81fafe7e7d41447aaad5d35f826c1bcea3678e813c736d797f205e0e2b5f4",
      },
    ],
    [
      "pdfjs-standard-fonts",
      {
        license: "BSD-3-Clause AND OFL-1.1",
        sha256: "07da03583280fb7bb13caafd8d6f9247eacadb527d731ad4021e9f2ef0210cbd",
      },
    ],
    [
      "canvas",
      {
        license: "MIT",
        sha256: "51a56ed6f373fde646646f1436047cd96fdbc6092c17f20e2dbfba08ac836ca4",
      },
    ],
    [
      "pixelmatch",
      {
        license: "ISC",
        sha256: "1100d08a35a8e4c22a7170650e3b285003726ed78c9e0534e2eeba37fa608bcd",
      },
    ],
  ]);
  for (const [id, truth] of expected) {
    const component = policyById.get(id);
    const provenance = provenanceById.get(id);
    assert.ok(component);
    assert.ok(provenance);
    assert.equal(component.license.spdx_expression, truth.license);
    assert.equal(component.source.provenance_status, "artifact-provenance-resolved");
    assert.equal(provenance.status, "cleared");
    assert.equal(provenance.resolved, true);
    assert.equal(provenance.artifact_sha256, truth.sha256);
  }

  const exactNotices = new Map([
    [
      "notices/acorn-8.19.0.LICENSE",
      "76a876cf886ff9be2a8b5e2e86514fed06223c8c9f0c1e9ee9606e93841e00b7",
    ],
    [
      "notices/acorn-walk-8.3.5.LICENSE",
      "c2d8184ea9becd063aa40be243e8c6ec2c4f72828fdfe4b0752664ef73e96ed3",
    ],
    [
      "notices/fflate-0.8.4.LICENSE",
      "0a1df3a083d0c010560aa342e87959c8c1070e6fd54545741f083f22d0c8b551",
    ],
    [
      "notices/pdfjs-cmaps.LICENSE",
      "aa92ab5a472974865a96fd4a4e9c13bb41bf6fe1b309cb6b8da48bc9e19839a2",
    ],
    [
      "notices/pdfjs-standard-fonts.LICENSE_FOXIT",
      "b578cdd2345840ada550bd12519533812320d5f1d21cf4c1c7e1b1b0a31c98b7",
    ],
    [
      "notices/pdfjs-standard-fonts.LICENSE_LIBERATION",
      "93fed46019c38bbe566b479d22148e2e8a1e85ada614accb0211c37b2c61c19b",
    ],
    [
      "notices/pixelmatch-8.0.0.LICENSE",
      "cfec0482fb785fe27e3b368a2d9e84bf7a61b275e83ec582bf288e98cd530bb0",
    ],
  ]);
  for (const [path, digest] of exactNotices) {
    assert.equal(
      new Bun.CryptoHasher("sha256")
        .update(await readFile(join(complianceRoot, path)))
        .digest("hex"),
      digest,
    );
  }

  const standardFonts = createArtifacts().cyclonedx.components.find(
    (component) => component.name === "PDF.js standard fonts",
  );
  assert.ok(standardFonts);
  assert.deepEqual(standardFonts.licenses, [
    { expression: "BSD-3-Clause AND OFL-1.1" },
  ]);
});

test("sharp source offer and cleared Canvas self-build record are complete", async () => {
  const sourceOffer = JSON.parse(
    await readFile(
      join(complianceRoot, libvipsSourceOffer),
      "utf8",
    ),
  ) as {
    status: string;
    corresponding_source: { revision: string };
    build: { patches: Array<{ uri: string; sha256: string }> };
    components: Array<{
      id: string;
      version: string;
      source_uri: string;
      notice_uri: string;
    }>;
  };
  assert.equal(sourceOffer.status, "operational");
  assert.equal(
    sourceOffer.corresponding_source.revision,
    "2f980c03e4bdb18da89c4761bfd9828d6b4dd158",
  );
  assert.ok(sourceOffer.build.patches.length > 0);
  assert.equal(
    new Set(sourceOffer.build.patches.map((patch) => patch.uri)).size,
    sourceOffer.build.patches.length,
  );
  assert.ok(
    sourceOffer.build.patches.every(
      (patch) => patch.uri.startsWith("https://") && /^[0-9a-f]{64}$/.test(patch.sha256),
    ),
  );
  assert.equal(sourceOffer.components.length, 29);
  assert.equal(
    new Set(sourceOffer.components.map((component) => component.id)).size,
    29,
  );
  assert.ok(sourceOffer.components.every((component) => component.version.length > 0));
  assert.ok(
    sourceOffer.components.every((component) =>
      component.source_uri.startsWith("https://"),
    ),
  );
  assert.ok(
    sourceOffer.components.every((component) =>
      component.notice_uri.startsWith("https://"),
    ),
  );
  assert.equal(
    sourceOffer.components.find((component) => component.id === "libvips")?.version,
    "8.18.8",
  );

  const evidence = await Bun.file(join(complianceRoot, "canvas-1.2.1-evidence.json")).json();
  const offer = await Bun.file(join(complianceRoot, "canvas-1.2.1-source-offer.json")).json();
  const native = inputs.provenance.records.find(record => record.component_id === "canvas-linux-x64-gnu");
  assert.equal(evidence.native_sha256, native?.artifact_sha256);
  assert.equal(evidence.sha512, native?.artifact_sha512);
  assert.equal(evidence.source_commit, native?.slsa_source_commit);
  assert.equal(evidence.skia_commit, native?.skia_submodule_commit);
  assert.equal(evidence.sbom_sha256, "192efa8a5cfb8e3a0e5da5dd202357ef3e13e986712ebd15a823406353e3b39e");
  assert.equal(offer.components.length, 143);
  assert.equal(Object.keys(evidence.records).length, 4);
  for (const [file, digest] of Object.entries(evidence.records)) {
    assert.equal(new Bun.CryptoHasher("sha256").update(await readFile(join(complianceRoot, file))).digest("hex"), digest);
  }
  const texts = await Promise.all(["RUST", "NATIVE"].map(kind =>
    readFile(join(complianceRoot, `notices/canvas-1.2.1-${kind}-NOTICES.md`), "utf8")));
  for (const entry of offer.components) {
    assert.match(entry.source, /^https:\/\//);
    assert.ok(texts.some(text => text.includes(`## ${entry.name}-${entry.version}\n`)));
  }

  const artifacts = createArtifacts();
  const sharpCdx = artifacts.cyclonedx.components.find(
    (component) => component.name === "sharp bundled libvips Linux x64",
  );
  const canvasCdx = artifacts.cyclonedx.components.find(
    (component) => component.name === "@napi-rs/canvas Linux x64 gnu native addon",
  );
  assert.ok(sharpCdx);
  assert.ok(canvasCdx);
  assert.equal(
    sharpCdx.properties.find(
      (property) => property.name === "compliance:source-offer-uri",
    )?.value,
    libvipsSourceOffer,
  );
  assert.equal(
    canvasCdx.properties.find(
      (property) => property.name === "compliance:evidence-record-uri",
    )?.value,
    "canvas-1.2.1-evidence.json",
  );
  assert.equal(
    canvasCdx.properties.find(
      (property) => property.name === "compliance:source-offer-uri",
    )?.value,
    "canvas-1.2.1-source-offer.json",
  );
  assert.equal(
    canvasCdx.properties.find(
      (property) => property.name === "compliance:residual-gate-reason",
    ),
    undefined,
  );
});

test("signed Arch tessdata provenance clears eng and osd release gates", () => {
  const provenanceByComponent = new Map(
    inputs.provenance.records.map((record) => [record.component_id, record]),
  );
  const expected = new Map([
    [
      "tessdata-eng",
      "daa0c97d651c19fba3b25e81317cd697e9908c8208090c94c3905381c23fc047",
    ],
    [
      "tessdata-osd",
      "e19f2ae860792fdf372cf48d8ce70ae5da3c4052962fe22e9de1f680c374bb0e",
    ],
  ]);
  for (const [componentId, digest] of expected) {
    const component = inputs.policy.components.find(
      (candidate) => candidate.id === componentId,
    );
    const provenance = provenanceByComponent.get(componentId);
    assert.ok(component);
    assert.ok(provenance);
    assert.equal(component.source.provenance_status, "artifact-provenance-resolved");
    assert.deepEqual(component.blocking_gate_ids, []);
    assert.equal(provenance.status, "artifact-resolved");
    assert.equal(provenance.resolved, true);
    assert.equal(provenance.artifact_sha256, digest);
    assert.ok(
      provenance.evidence.some((entry) =>
        entry.includes("pacman -Qkk reports 0 altered"),
      ),
    );
    assert.ok(provenance.evidence.some((entry) => entry.includes("990fffb9b7a9b52d")));
  }
});

test("notice inventory covers every component in both directions", async () => {
  const policy = inputs.policy;
  const componentIds = new Set(policy.components.map((component) => component.id));
  const entriesById = new Map(inputs.notices.entries.map((entry) => [entry.id, entry]));
  for (const entry of inputs.notices.entries) {
    assert.ok(entry.release_required);
    if (entry.status === "installed") {
      const files = Object.entries(entry.installed_sha256 ?? {});
      assert.ok(files.length > 0);
      for (const [file, hash] of files) {
        assert.match(file, /^(lib|licenses)\//);
        assert.match(hash, /^[a-f0-9]{64}$/);
      }
    }
    assert.ok(
      entry.component_ids.every((componentId) => componentIds.has(componentId)),
    );
    if (entry.status === "collected") {
      assert.ok(entry.planned_path && entry.planned_path.startsWith("notices/"));
      assert.ok(await Bun.file(join(complianceRoot, entry.planned_path)).exists());
    }
  }
  for (const component of policy.components) {
    for (const noticeId of component.notice_ids) {
      const entry = entriesById.get(noticeId);
      assert.ok(entry);
      assert.ok(entry.component_ids.includes(component.id));
    }
  }
});

test("sky-cua keeps its proprietary UNLICENSED designation", () => {
  const skyCua = inputs.policy.components.find(
    (component) => component.id === "sky-cua",
  );
  assert.ok(skyCua);
  assert.equal(skyCua.name, "@heliasar/sky-cua");
  assert.equal(
    skyCua.license.designation,
    "LicenseRef-Heliasar-Proprietary/UNLICENSED",
  );
  assert.equal(skyCua.license.spdx_expression, "LicenseRef-Heliasar-Proprietary");
  assert.equal(skyCua.source.provenance_status, "artifact-provenance-resolved");
  const provenance = inputs.provenance.records.find(
    (record) => record.component_id === "sky-cua",
  );
  assert.ok(provenance);
  assert.equal(provenance.status, "artifact-resolved");
  assert.equal(provenance.resolved, true);
  assert.equal(
    provenance.artifact_sha256,
    "3a534bbe3fe4793d645d87ddb6b1c7267a4468002546806e9125a8dc530fc5bd",
  );
});

test("CycloneDX and SPDX output is deterministic and contains every component", async () => {
  const first = createArtifacts();
  const second = createArtifacts();
  assert.deepEqual(first, second);

  const cdxPath = join(complianceRoot, "sbom.cdx.json");
  const spdxPath = join(complianceRoot, "sbom.spdx.json");
  assert.equal(await readFile(cdxPath, "utf8"), renderJson(first.cyclonedx));
  assert.equal(await readFile(spdxPath, "utf8"), renderJson(first.spdx));
  assert.equal(first.cyclonedx.components.length, expectedComponents.size);
  assert.equal(first.spdx.packages.length, expectedComponents.size + 1);
  assert.deepEqual(
    sorted(
      first.cyclonedx.components.map(
        (component) =>
          component.properties.find(
            (property) => property.name === "compliance:disposition",
          )?.value ?? "",
      ),
    ),
    sorted(inputs.policy.components.map((component) => component.disposition)),
  );
  const skyCuaPackage = first.spdx.packages.find(
    (packageRecord) => packageRecord.name === "@heliasar/sky-cua",
  );
  assert.ok(skyCuaPackage);
  assert.match(
    skyCuaPackage.licenseComments ?? "",
    /LicenseRef-Heliasar-Proprietary\/UNLICENSED/,
  );
});

test("policy schema and templates expose the compliance contract", async () => {
  const schema = JSON.parse(
    await readFile(join(complianceRoot, "policy.schema.json"), "utf8"),
  ) as { required: string[]; $defs: Record<string, unknown> };
  assert.ok(schema.required.includes("components"));
  assert.ok(schema.required.includes("blocking_gates"));
  assert.ok(schema.$defs.component);
  assert.ok(schema.$defs.gate);

  const provenanceTemplate = await readFile(
    join(complianceRoot, "provenance.template.json"),
    "utf8",
  );
  const sourceOfferTemplate = await readFile(
    join(complianceRoot, "source-offer.template.md"),
    "utf8",
  );
  const sourceOfferRecordTemplate = await readFile(
    join(complianceRoot, "source-offer-record.template.json"),
    "utf8",
  );
  for (const requiredField of [
    "component_id",
    "source_uri",
    "artifact_sha256",
    "sha256_scope",
    "license_source_uri",
  ]) {
    assert.match(provenanceTemplate, new RegExp(requiredField));
  }
  for (const requiredField of [
    "Corresponding source",
    "Build and composition record",
    "License and notices",
    "Binary/archive SHA-256",
  ]) {
    assert.match(sourceOfferTemplate, new RegExp(requiredField));
  }
  for (const requiredField of [
    "corresponding_source",
    "configure_flags",
    "component_notices",
    "valid_until",
  ]) {
    assert.match(sourceOfferRecordTemplate, new RegExp(requiredField));
  }
});

const _policyTypeCheck: CompliancePolicy | undefined = inputs.policy;
void _policyTypeCheck;

test("every npm input embedded in the host has a frozen pin and notice", async () => {
  const root = join(complianceRoot, "..");
  const metadata = await Bun.file(join(root, "out/host-inputs.json")).json();
  const packages = Bun.JSONC.parse(await Bun.file(join(root, "bun.lock")).text()).packages;
  const embedded = new Set(Object.keys(metadata.outputs["./cli.js"].inputs)
    .filter(path => path.startsWith("node_modules/"))
    .map(path => path.split("/")[1]));
  const notices = inputs.notices.entries.flatMap(entry =>
    Object.keys(entry.installed_sha256 ?? {}).filter(path => path.startsWith("licenses/host/")));
  // Acorn is also shipped as an installed runtime package with its own license.
  assert.deepEqual(embedded, new Set(["acorn", ...notices.map(path => path.split("/")[2])]));
  for (const path of notices) {
    const name = path.split("/")[2]!;
    const record = inputs.provenance.records.find(item => item.component_id === name);
    const component = inputs.policy.components.find(item => item.id === name);
    assert.ok(record?.artifact_sha512 && component);
    assert.equal(packages[name][0], `${name}@${component.version}`);
    assert.equal(packages[name].at(-1), "sha512-" + Buffer.from(record.artifact_sha512, "hex").toString("base64"));
    const license = await readFile(join(root, "node_modules", name, "LICENSE"));
    const entry = inputs.notices.entries.find(item => item.component_ids.includes(name));
    assert.equal(new Bun.CryptoHasher("sha256").update(license).digest("hex"), entry?.installed_sha256?.[path]);
  }
});
