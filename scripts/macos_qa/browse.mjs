import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { createConnection } from "node:net";
import { pathToFileURL } from "node:url";

const [root, url, profile, screenshot, phase] = process.argv.slice(2);
async function caller(session_id) {
  const module = pathToFileURL(root + "/browser/browser-client.mjs");
  module.searchParams.set("session", session_id);
  const { setupBrowserRuntime } = await import(module.href);
  const globals = {
    console,
    nodeRepl: {
      env: {
        SKY_CUA_CODEX_BROWSER_SOCKET_PATH:
          process.env.SKY_CUA_CODEX_BROWSER_SOCKET_PATH,
      },
      nativePipe: {
        createConnection: async (path) => createConnection(path),
        listDirectory: async () => [],
      },
      requestMeta: { session_id, turn_id: "counter" },
    },
  };
  await setupBrowserRuntime({ globals });
  const [info] = await globals.agent.browsers.list();
  assert.equal(info.transport, "opencode_browse");
  assert.equal(info.metadata.profile, profile);
  if (phase === "profile") {
    assert.ok(info.id === "browse:" + process.env.QA_EXPECTED_PROFILE);
  }
  return globals.agent.browsers.get(info.id);
}

if (phase === "profile") {
  const agent = await caller("fixture-profile");
  const tab = await agent.tabs.new();
  try {
    await tab.goto(new URL("/profile-counter", url).href);
    const nodes = await tab.dom_cua.get_visible_dom();
    const button = nodes.find((n) => n.role === "button" && n.text === "Increment");
    assert.ok(button);
    const increment = tab.playwright.getByRole("button", { name: "Increment", exact: true });
    assert.equal(await increment.count(), 1);
    await increment.click();
    await assert.rejects(() => tab.dom_cua.click({ node_id: button.node_id }), /stale|ref/i);
    assert.match(await tab.playwright.domSnapshot(), /Counter 1\b/);
  } finally {
    await tab.close();
  }
  process.exit(0);
}

if (phase === "restart") {
  const agent = await caller("fixture-restart");
  const { id, node_id } = JSON.parse(await readFile("fixture.json", "utf8"));
  assert.deepEqual(
    (await agent.tabs.list()).map((t) => t.id),
    [id],
  );
  const tab = await agent.tabs.get(id);
  await assert.rejects(() => tab.dom_cua.click({ node_id }), /stale|ref/i);
  assert.match(await tab.playwright.domSnapshot(), /Counter 0\b/);
  await tab.close();
  assert.deepEqual(await agent.tabs.list(), []);
  console.log(
    "PASS restored exact tab after both restarts and refused old ref",
  );
  process.exit(0);
}
if (phase === "lend") {
  const agent = await caller("fixture-lend");
  const [lent] = await agent.user.openTabs();
  assert.equal(lent.url, new URL("/foreground", url).href);
  const tab = await agent.user.claimTab(lent);
  try {
    assert.match(await tab.playwright.domSnapshot(), /Foreground/);
    const handoff = await tab.capabilities.get("browserAuth");
    const ack = await handoff.request({ message: "Confirm the QA fixture" });
    assert.equal(ack.outcome, "continued");
    assert.match(await tab.playwright.domSnapshot(), /Foreground/);
  } finally {
    await tab.close();
  }
  assert.deepEqual(await agent.user.openTabs(), []);
  assert.deepEqual(await agent.tabs.list(), []);
  console.log("PASS user lend, handoff, continuation and release");
  process.exit(0);
}

async function verifyLocators(owner, other) {
  const page = await owner.tabs.new();
  const href = new URL("/locators", url).href;
  const hits = async () => (await fetch(new URL("/hits", url))).json();
  const pw = page.playwright;
  const save = pw.locator("#scope").getByRole("button", { name: "Save", exact: true });
  try {
    await page.goto(href);
    assert.equal(pw.evaluate, undefined);
    const missing = pw.getByText("Missing");
    assert.equal(await missing.count(), 0);
    await assert.rejects(() => missing.click({ timeoutMs: 200 }), /zero matches/i);

    assert.equal(await pw.getByText('Save"); throw Error("not code').count(), 0);
    assert.equal(await pw.getByLabel("city").count(), 1);
    assert.equal(await pw.getByPlaceholder("Town", { exact: true }).count(), 1);
    const frame = pw.frameLocator("iframe");
    assert.equal(await frame.getByText("Save").count(), 1);
    const filtered = frame.locator("button", { hasText: "Missing" });
    await assert.rejects(() => filtered.count(), /unsupported Browse locator/i);
    await assert.rejects(() => filtered.click(), /unsupported Browse locator/i);
    assert.equal(await pw.getByRole("button", { name: "Save" }).count(), 2);
    assert.doesNotMatch(await pw.domSnapshot(), /Omitted/);
    const omitted = pw.getByTestId("save");
    assert.equal(await omitted.count(), 2);
    await assert.rejects(() => omitted.click(), /multiple matches/i);

    const changing = pw.getByText("Changing", { exact: true });
    assert.equal(await changing.count(), 1);
    await pw.getByText("Duplicate").click();
    await assert.rejects(() => changing.click(), /multiple matches/i);
    assert.equal(await changing.count(), 2);
    const foreign = await other.tabs.get(page.id);
    await assert.rejects(
      () => foreign.playwright.locator("#scope").getByText("Save").click(),
      /owner|group|belong/i,
    );
    assert.deepEqual(await hits(), []);
    assert.equal(await save.count(), 1);
    await save.click();
    assert.deepEqual(await hits(), ["/hit/save"]);
    await pw.getByRole("button", { name: "Twice" }).dblclick();
    assert.deepEqual(await hits(), ["/hit/save", "/hit/double"]);
  } finally {
    await page.close();
  }

  const replacement = await owner.tabs.new();
  try {
    await replacement.goto(href);
    await assert.rejects(() => save.click(), /owner|group|belong|missing|revoked|member|tab/i);
    assert.deepEqual(await hits(), ["/hit/save", "/hit/double"]);
  } finally {
    await replacement.close();
  }
  console.log("PASS live zero, scoped, frame, omitted and changing matches, foreign and stale refusal, one click and one double-click");
}

const [a, b] = await Promise.all([caller("fixture-a"), caller("fixture-b")]);
await verifyLocators(a, b);
const [first, second] = await Promise.all([a.tabs.new(), b.tabs.new()]);
try {
  assert.deepEqual(
    (await a.tabs.list()).map((t) => t.id),
    [first.id],
  );
  assert.deepEqual(
    (await b.tabs.list()).map((t) => t.id),
    [second.id],
  );
  const foreign = await b.tabs.get(first.id);
  await assert.rejects(() => foreign.close(), /owner|group|belong/i);
  await first.goto(url);
  const nodes = await first.dom_cua.get_visible_dom();
  const button = nodes.find(
    (n) => n.role === "button" && n.text === "Increment",
  );
  assert.ok(button);
  await assert.rejects(
    () => first.playwright.getByText("Missing").click({ timeoutMs: 200 }),
    /zero matches/i,
  );
  // A confirmed refusal leaves the previous ref usable after revalidation.
  await first.dom_cua.click({ node_id: button.node_id });
  await assert.rejects(
    () => first.dom_cua.click({ node_id: button.node_id }),
    /stale|ref/i,
  );
  assert.match(await first.playwright.domSnapshot(), /Counter 1\b/);
  const bytes = await first.screenshot();
  assert.equal(Buffer.from(bytes).subarray(1, 4).toString(), "PNG");
  await writeFile(screenshot, bytes);
  console.log(
    "Sky JS: distinct callers, rejected foreign close, ref click, stale refusal, Counter 1, PNG",
    bytes.length,
  );
} finally {
  await Promise.all([first.close(), second.close()]);
}
assert.deepEqual(await a.tabs.list(), []);
assert.deepEqual(await b.tabs.list(), []);
const agent = await caller("fixture-restart");
const tab = await agent.tabs.new();
await tab.goto(url);
const node = (await tab.dom_cua.get_visible_dom()).find(
  (n) => n.role === "button",
);
assert.ok(node);
await writeFile(
  "fixture.json",
  JSON.stringify({ id: tab.id, node_id: node.node_id }),
);
process.exit(0);
