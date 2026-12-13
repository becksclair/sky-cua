# Computer Use JavaScript

Use `const { sky } = await import("@heliasar/sky-cua")` in the installed REPL. The facade connects to the running service. The host owns startup and restart. Each connection checks the service capabilities before dispatch.

On macOS, `"list_apps" in sky` is true. Choose a window from `await sky.list_apps()` by its exact PID and window ID. Inspect `const shot = await sky.get_app_state({ request_id: "before", target: { pid, window_id } })`. Read `shot.image` and `shot.appshot.semantic_projection.elements`. Check the Accessibility status and coverage. Use image pixels directly, including on scaled captures.

Pass `observation: shot.observation` to every action. For example, `await sky.click({ observation: shot.observation, x, y })` clicks a pixel in that window. Use `set_value` with an observed editable `element_index` and a string `value` for direct Accessibility editing. A fallback may bring the window forward. Read the diagnostics and capture again to verify the change. Discard old observations after a new capture, a dialog change or a service restart. Range selection and Linux full-screen screenshots are unavailable on macOS.

On Linux use `get_screenshot` for full-screen captures. WebP is the default screenshot encoding. Preserve response metadata and emit images through `nodeRepl.emitImage`.

On disconnect, surface the structured transport error. A request rejected before writing is not dispatched; a disconnect after writing is ambiguous and must not be retried automatically.
