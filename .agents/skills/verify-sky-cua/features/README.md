# Isolated X11 feature map

Choose by changed behavior. Combine rows for shared input or observation
changes. Use the full run for lifecycle, routing or uncertain impact.

| Changed behavior | `--journey` | Evidence required |
| --- | --- | --- |
| Desktop discovery and diagnostics | `smoke` | `tools-list.json` advertises the exercised tools without browser or phone tools. MCP `doctor` reports X11 on the chosen display. |
| Isolated app launch and window listing | `semantic` or either other app journey | `desktop_launch_app` starts Zenity. Its unique title appears in `list_resources` windows and `observe`. The process has the private display and bus, no Wayland display, and the title is absent on queryable host X displays. |
| Text editing and button activation | `semantic` | `desktop_set_value` writes the token. A fresh observation supplies the OK button for `desktop_action` activate. |
| Keyboard input | `keyboard` | `desktop_keyboard` types the token and presses Return. Include `pointer` for selection replacement. |
| Capture, drag and click | `pointer` | `capture_desktop` returns the 1280×800 primary display and a window crop matching observed bounds. A crop-local drag selects a placeholder, typing replaces it, and clicking OK submits it. |

Every app journey needs changed text in a fresh observation, exact token output,
exit 0 and a successful window list showing the dialog gone. The pointer fixture
uses measured fractions of a fixed Zenity layout. Inspect its saved crop on a
miss. Report unqueryable displays and unexercised operations separately.
The harness disables the cursor overlay to protect the regular service’s socket.
These journeys do not cover the overlay, Wayland, other platforms, secondary clicks,
scrolling or cross-window drags.
