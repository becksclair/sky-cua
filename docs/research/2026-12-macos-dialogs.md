# macOS window ownership and dialog probes

Run `just verify-macos-smokes dialogs` in the [disposable guest](2026-12-macos-desktop-probes.md).
The suite uses a synthetic TextEdit document and two AppKit windows in
one process. The guest must have Accessibility, Screen Recording and
input posting permission. Release the worktree's lease after the batch.

## What changed on macOS 26.6.2

In the original TextEdit reproduction the window server put an untitled
popover ahead of the document. Accessibility still reported the document
as the focused window and a text field under an AXPopover as the focused
element. The popover extended 81 points to the left of the document.
Treating the first server window as focused gave the popover its own
document identity. A window-only screenshot lost the rename controls.

| Guest case | Independent evidence | Outcome through the daemon |
| --- | --- | --- |
| TextEdit rename | AXTextField under AXPopover | One document ID throughout. The stale Escape failed, fresh typing changed the field, and Return renamed the file with its contents intact. |
| Two documents | Blue and green backgrounds and separate button logs | Each action reached its own window. Moving a document invalidated an old pixel click and preserved keyboard delivery. Giving the windows identical titles and frames prevented a pending sheet action. |
| Attached sheet | AXFocusedWindow was an AXSheet under the document | The owner retained focus and its capture included the magenta sheet. A replacement at the same bounds invalidated the old button. |
| Attached popover | AXFocusedUIElement ancestry led through AXPopover to the owner | A button wholly outside the parent was reported visible and accepted a pixel click. Replaying the same click after dismissal failed. |
| Independent panel | AXDialog with AXModal set, server layer 8 | The panel had its own ID, focus and pixels. Neither document accepted a press until dismissal. |

The capture includes only the parent and its one verified attachment on
one display. With 60 points of the document off the left edge, the
485-point visible capture still delivered a sheet click. Movement checks
use the original document frame. Two simultaneous popovers blocked their
owner and left the sibling focused and actionable. The sibling also
accepted input with 65 windows. A 34-level control returned
`AccessibilityCoverageLimited` without receiving a press.
The probes check the control log and post-action state separately from
dispatch. Raw images and AX payloads stay in private guest evidence.

## Reference decisions

[Cua's exact-target checks](https://github.com/trycua/cua/blob/d44f3550701f4dc04322dcee43ba3e53089396fc/libs/cua-driver/rust/crates/platform-macos/src/ax/exact_target.rs)
illustrate why AXWindow alone cannot identify a sheet control. We bound
the AXParent walk and require a unique same-process server frame.
[Peekaboo's dialog handling](https://github.com/openclaw/Peekaboo/tree/61fe1417660c98f9dcb3eb3e93bb9089a50ccc87/Core/PeekabooAutomationKit/Sources/PeekabooAutomationKit/Services/UI)
informed the pre-action identity check. Its
[asymmetric capture fixture](https://github.com/openclaw/Peekaboo/tree/61fe1417660c98f9dcb3eb3e93bb9089a50ccc87/Apps/CLI/TestFixtures/ExactWindowCapture)
inspired the contrasting colors. Our fixture requires attached pixels
to appear in the owner's image. No private AX window-ID API is needed.
