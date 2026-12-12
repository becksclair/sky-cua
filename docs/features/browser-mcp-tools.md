# Browser MCP tools

The `user_chrome` target uses [OpenCode Browse](opencode-browse.md).
Verify the selected profile with `status(component="browser")`. The live
status and [matrix](../../packages/browser-use/fixtures/browse.json) describe
available operations. For upgrades see [Linux capability changes](../operations/browser-control-plane-migration.md#linux-capability-changes).

1. List tabs with `list_resources(surface="browser", resource="tabs")`.
   Reuse a task-owned tab or claim a tab explicitly lent for this purpose.
   `browser_open` creates a new owned tab. Never claim it again.
2. Use `browser_navigate` and `observe(surface="browser", tab_id=...)`.
   Keep the latest matching `appshot_id` and opaque refs. After navigation,
   handoff or a stale result, re-observe before sending input.
3. Use `browser_input` for click, typing or keys and `browser_scroll` for
   viewport deltas. Inspect the new page state. Use `capture_screen` for
   a browser screenshot. Desktop and browser coordinates differ.

A dispatched input alone does not establish a successful change. Confirm the
intended result from the next observation. If a reply is lost, check state
before deciding how to continue. Never automatically repeat a mutation.
