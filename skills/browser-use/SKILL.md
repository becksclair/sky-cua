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
pairing. Never switch profiles, use a legacy extension as fallback or
substitute a host-provided in-app browser.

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
- On the legacy Linux transport, pin a browser with `SKY_CUA_BROWSER=brave`, `chrome`, or `chromium`.
- Prefer reusing an existing tab.
- `browser_open` creates a new session-owned tab on every call, so repeated opens leave a pile of Codex tabs in the user's browser.
- List tabs before opening a new tab.
- Claim a relevant existing tab such as active/about:blank.
- Navigate the claimed tab and keep reusing its `tab_id`.
- `browser_open` and navigation return the destination AppShot. Before any other state-changing page input, retain the latest exact `appshot_id` for that tab/document and pass it to the action.
- Open a fresh tab only when no existing tab can serve.
- Never claim or drive privileged internal pages such as `chrome://*`, `devtools://*`, `view-source:*`, or the extensions page.
- Privileged internal pages are not CDP page targets, and claiming or navigating them can hang and wedge the debugger transport.
- Open a fresh tab when only internal tabs exist.
- The legacy Linux runtime retries stale session/debugger attachment once per action; treat later attachment failures as real.
- On legacy Linux, on the exact `Cannot access a chrome-extension:// URL of different extension` attach diagnostic, read [foreign-extension-attach.md](references/foreign-extension-attach.md) and follow its conditional recovery.

## Coordinates

- Treat browser coordinates as normalized CSS pixels: screenshot pixels, observation bounds, and action coordinates line up one-to-one, so never divide them by `devicePixelRatio`.
- Screenshots show only the visible viewport; scroll and re-capture for off-screen targets.
- Any scroll, resize, navigation, or tab switch invalidates coordinates from the prior observation or capture.
- On legacy Linux, an element `ref` does not go stale from page movement because the service re-resolves it live; prefer it after a re-render or scroll.
- Desktop coordinates are a different space; never reuse desktop screenshot or `observe(surface="desktop")` coordinates in browser actions.

## Observe and finish

- Prefer `observe(surface="browser", tab_id=...)` for the screenshot, title, URL, viewport, visible text, actionable bounds, per-element `ref` values, document generation, and canonical `appshot_id` captured together.
- Defaults are compact; on dense pages use element query, offset, and limit controls, use `text_limit: 0` for controls-only snapshots, and raise text limits only when page text is the task.
- If an AppShot reports `capture_outcome.status="deadline_exceeded"` with `retryable=true`, retry observation once, optionally with a larger `capture_timeout_ms`; do not treat that structured capture deadline as a debugger attachment failure.
- A `BrowserPixelsUnavailable` diagnostic means the browser window is likely minimized and rendered no frame: the text and elements are valid, but do not retry for pixels. If you need the image, restore the window (for example with `activate_window`) and observe again.
- Use the image attached to browser `observe` for visual layout and pixel targeting; `capture_screen` remains a focused screenshot call but does not replace the AppShot action fence.
- Pass the latest matching `appshot_id` to every state-changing browser input. A destination AppShot returned by open/navigation can supply it; an extra observe call is not required while it remains valid. `AppShotRequired` proves the rejected side effect did not run and includes a fresh recovery AppShot. Inspect that state before continuing with its id.
- Tool success means only that input was dispatched, so verify consequential changes with a fresh observation or screenshot.
- After a definitive failure, if fresh evidence shows no intended change, re-observe, correct the current field or target state, and retry the action once; if it is still unchanged, stop and report the failure.
- Stop only after fresh browser evidence confirms the requested page state, and report URL, text, or visual state from that evidence.

## Actions

- If `browser_rank` is advertised, it can resolve a target-selection intent before an action. Supply `exact_name` (and optionally `exact_role`) when known so deterministic matching runs first. On `status="selected"`, use its returned `ref` and `appshot_id` directly with `browser_input`; on `unresolved`, inspect the reason and current page instead of guessing coordinates. Ranking already includes its configured model fallback; use it for unresolved intent-to-target work, not after you have already selected an exact target.

- Keep `tab_id`, `appshot_id`, `operation`, coordinates, deltas, and text as top-level tool fields; never pack JSON or action fields into an id string.
- `browser_input(operation="click")` moves the visible browser agent cursor before clicking; call `browser_move_mouse` first only for hover or cursor placement without a click.
- Prefer a `ref` from the latest `observe(surface="browser")` over `x`/`y` for actionable controls.
- `browser_input(operation="click", ref=...)` re-finds, scrolls into view, hit-tests, and dispatches a real trusted click at the element's current center.
- `browser_input(operation="type_text", ref=..., text=...)` re-finds, scrolls into view, hit-tests, and types into the element at its current position.
- A `ref` is opaque and must be passed verbatim; never parse or build one.
- Reserve `x`/`y` for pixel targets with no discrete element, such as a canvas or map region.
- Typing by `ref` focuses the field and types in one step, and `type_text` with `ref` requires non-empty `text`.
- On `BrowserElementUnresolved` or `BrowserElementNotActionable`, re-observe for fresh refs and retry.
- On legacy Linux, do not discard a `ref` merely because a re-render may have moved it; the service re-resolves it live. Re-observe only when the diagnostic says it is unresolved or non-actionable.
- `BrowserElementUnresolved` means the page changed and the ref matches nothing; `BrowserElementNotActionable` means the element is hidden, off-screen, or covered.
- Do not pixel-guess an unresolved or non-actionable target, and do not use `browser_eval` to find and click elements.
- `browser_scroll` requires non-zero `delta_x` or `delta_y`; omit x/y for viewport scroll, or provide both to move the cursor there and scroll the browser-selected container with viewport fallback.
- On Browse, omit x/y for viewport scroll. Legacy Linux uses scripted DOM scrolling.
- `browser_input(operation="type_text")` inserts literal text into the focused control; without a `ref`, focus the control first.
- `browser_input(operation="press_key")` handles focused controls and page shortcuts; use literal keys such as `Enter`, `Escape`, `Tab`, `Ctrl+K`, and `Ctrl+L`.
- To replace field contents, focus the field and press `Ctrl+A` before typing or pressing `Backspace`.
- Browser URLs must be HTTP(S) or exactly `about:blank`.
