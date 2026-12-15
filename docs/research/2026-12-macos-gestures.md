# Covered macOS pointer gestures

Run the [desktop probes](2026-12-macos-desktop-probes.md#reproduce-in-a-disposable-guest)
with `all` for native controls, Brave and Electron. The tests use synthetic
windows on a single display. Both engine windows host the same page. A
second process covers both, with the sibling above the target.

| Request | Observed result on macOS 26.6.2 |
| --- | --- |
| Single secondary click | The covered page opened one context menu at the requested offset. The item “Inspect token” appeared in the target. |
| Drag | The page moved its token 180 points. The release arrived at x = 210 relative to the track. |
| Pointer move | Posting a move to the covered window produced no hover response. The guarded foreground path brought Brave forward, moved the real pointer and triggered hover. |
| Interrupted Electron drag | Dropping the backend future and moving the window each produced an early release. On closure the target disappeared. Neither surviving window received the gesture. |

The [fixture](../../scripts/macos_qa/gestures.js) reports changes through
window titles. The [runner](../../scripts/macos_qa/gestures.py) samples the
front app, pointer, button state, window order and covering hit, and compares
the sibling and cover before and after input. The cover also samples its
active state, stack, pointer and buttons during background delivery. No
sample showed a change. Brief changes between samples remain possible.
Fully covered renderers can defer painting and accessibility updates. After
recording the covered results, the runner shrinks the cover and reads back
the menu item and token bounds. The private window captures showed both.

## Limits

Background delivery requires an inactive Chromium engine, window-local
event support and both endpoints inside one measured document. The test
uses a page menu and a control that tracks a press through release. Electron
reported zero for DOM `buttons` on intermediate moves. Controls that poll
physical buttons, native menu tracking and system drag-and-drop may behave
differently. Posting an event cannot confirm the effect. Observe the target
before further input. An interruption after mouse-down returns an unknown
outcome and never retries the gesture through another route.

The cancellation probe drops `execute_action` after the target reports a
press. At the time of this probe, MCP cancellation notifications applied
only to browser operations. In a separate Electron run a notification sent
during mouse-down let the drag run to the destination. For the current
behavior, see [desktop input cancellation](../features/macos-desktop-backend.md)
and the installed `cua-cancellation` probe. Both macOS drag paths use fixed
timing regardless of `duration_ms`.

The held-event sequence and release rules draw on
[Cua's mouse driver](https://github.com/trycua/cua/blob/d44f3550701f4dc04322dcee43ba3e53089396fc/libs/cua-driver/rust/crates/platform-macos/src/input/mouse.rs)
and [Peekaboo's pointer lifecycle](https://github.com/openclaw/Peekaboo/blob/61fe1417660c98f9dcb3eb3e93bb9089a50ccc87/Core/PeekabooAutomationKit/Sources/PeekabooAutomationKit/Services/UI/ExactWindowHeldPointerLifecycle.swift).
[Cua's hover notes](https://github.com/trycua/cua/blob/d44f3550701f4dc04322dcee43ba3e53089396fc/libs/cua-driver/rust/crates/platform-macos/src/input/hover.rs)
also distinguish posted moves from tracking callbacks. These probes use
ordinary daemon input without renderer injection or remote debugging.
