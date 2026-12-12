# Browser JavaScript

Import `setupBrowserRuntime` from `@heliasar/browser-use`, call
`await setupBrowserRuntime({ globals: globalThis })` once, then retain the
installed global `agent` and a selected `browser` from `agent.browsers.*`.
Setup returns no Agent; never assign its return value. Call
`await browser.documentation()` to discover the installed command surface; use
`agent.documentation.get(name)` for a named guidance document.
`agent.browsers.*` owns browser discovery, tabs, groups, navigation, snapshots,
screenshots, interaction, and tab-scoped `playwright`.

For external Chromium, use the configured Sky socket and verify the paired
profile on the exact `browse:<id>` entry with `transport === "opencode_browse"`.
Check its effective commands before use. Open a tab or claim an explicitly
lent one. A new tab already belongs to its creator.

For an explicit Browser plugin request (including a plugin mention/reference)
or in-app Browser request, go directly to this persistent JavaScript path.
Inspect `await agent.browsers.list()` and select
`await agent.browsers.get("iab")` without probing Browse
first. The matching list entry must have
`type === "iab"`, `transport === "host_provided_iab"`, and the current Codex
session identity. Never substitute Browse for IAB.

`await tab.screenshot()` returns image bytes; emit them directly with
`await nodeRepl.emitImage(bytes)`. Screenshot capture or emission does not
require `markDeliverable()` or another tab-retention call.
