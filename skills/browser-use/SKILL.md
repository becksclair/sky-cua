---
name: browser-use
description: "Use sky-cua browser MCP tools for page content in a claimed/open desktop Chrome-family tab, including tab control, snapshots, screenshots, clicks, typing, keys, and scrolling; do not use for browser chrome/toolbars, extension pages, browser permission popups, OS/native UI, desktop windows, or Android/phone browser tasks."
---

# Browser Use

Use browser tools only for page content in a claimed or opened desktop
Chrome-family tab. Browser chrome/toolbars, Chrome internal pages, extension or
permission UI, native file pickers, OS dialogs, and desktop windows require the
desktop surface when it is enabled; Android or phone-browser UI requires the phone
surface when enabled. Otherwise report that the task requires a disabled surface.

## Identify the backend

Run `status(component="browser")` first. For `opencode_browse`, verify the exact
paired id and profile name and check the effective commands. If disconnected
or mismatched, stop and report the selection problem. The user manages
pairing. Never switch profiles or substitute the in-app browser.

Browse lists this caller's tabs and explicitly lent tabs. Claim only a tab the
user intended to lend. Respect read-only, site restrictions and revocation.
Pause during handoff until the user continues. Re-observe after each action,
navigation or reconnect. Use fresh refs from the latest AppShot. Browse
supports viewport scroll deltas through MCP. Its snapshots can omit elements,
so never infer uniqueness from the snapshot. In JS, check the selected
browser's documentation for live locator support. Use literal text, role,
label, placeholder, test id or CSS, scoped to a parent or frame as needed.
`count()` returns the live total including zero. `click()` and `dblclick()`
each require one live match when Browse resolves the action. Narrow ambiguous locators and
verify the result independently. Browse has no generic
evaluation, mouse move, history or file bridge. Check the effective tool list.
For JS, `tab.close()` returns a lent tab or closes a task-created tab. After
a lost reply, inspect state and never replay the mutation.

## Ownership

- List browser tabs with `list_resources(surface="browser", resource="tabs")`.
- Read page state with `observe(surface="browser", tab_id=...)`.
- Capture browser screenshots with `capture_screen(surface="browser", tab_id=...)`.
- Send page input with `browser_input`.
- Target only `user_chrome`, the user's running Chrome-family browser.
- Reuse an owned tab or claim an explicitly lent tab. Otherwise call `browser_open` once.
- A newly opened tab already belongs to this session. Keep its `tab_id` for subsequent navigation.
- `browser_open` and navigation return the destination AppShot. Before any other state-changing page input, retain the latest exact `appshot_id` for that tab/document and pass it to the action.
- Never claim or drive privileged internal pages such as `chrome://*`, `devtools://*`, `view-source:*`, or the extensions page.

## Coordinates

- Use CSS viewport points only when targeting a pixel, such as a canvas region.
- Check the current screenshot and viewport before using a point. Re-capture after scrolling, resizing, navigating, or switching tabs.
- Keep desktop and browser coordinates separate.

## Observe and finish

- Use `observe(surface="browser", tab_id=...)` for the current page and refs. Snapshots can omit controls and do not establish visibility or bounds.
- `capture_screen` gives a separate screenshot. It cannot replace an AppShot for action fencing.
- Pass the latest matching `appshot_id` to every state-changing browser input. A destination AppShot returned by open/navigation can supply it; an extra observe call is not required while it remains valid. `AppShotRequired` proves the rejected side effect did not run and includes a fresh recovery AppShot. Inspect that state before continuing with its id.
- Tool success means only that input was dispatched, so verify consequential changes with a fresh observation or screenshot.
- After a definitive failure, if fresh evidence shows no intended change, re-observe, correct the current field or target state, and retry the action once; if it is still unchanged, stop and report the failure.
- Stop only after fresh browser evidence confirms the requested page state, and report URL, text, or visual state from that evidence.

## Actions

- Prefer a fresh `ref` for `browser_input` click and type actions. Treat it as opaque. If the page changed, observe again.
- For `browser_scroll`, pass a nonzero `delta_x` or `delta_y`. Omit coordinates for viewport scrolling.
- `browser_input(operation="type_text")` inserts literal text into the focused control; without a `ref`, focus the control first.
- `browser_input(operation="press_key")` handles focused controls and page shortcuts; use literal keys such as `Enter`, `Escape`, `Tab`, `Ctrl+K`, and `Ctrl+L`.
- To replace field contents, focus the field and press `Ctrl+A` before typing or pressing `Backspace`.
- Browser URLs must be HTTP(S) or exactly `about:blank`.
