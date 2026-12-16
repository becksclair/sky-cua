# macOS window ownership and dialog probes

Run `just verify-macos-smokes dialogs` in the [disposable guest](2026-12-macos-desktop-probes.md).
The suite uses a synthetic TextEdit document and two AppKit windows in
one process. The guest must have Accessibility, Screen Recording and
input posting permission. Release the worktree's lease after the batch.

Run `just verify-macos-smokes dialogs-installed` for the installed MCP
launcher and JavaScript facade. Set `MACOS_QA_ARCHIVE` to reuse a local
Darwin archive. The guest runner starts the installed service executable
directly and checks the socket peer, executable path and manifest hash.
This checks delivery under the runner's existing grants. It does not
exercise service startup by macOS or request new permissions.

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
| Overlapping popovers | Two 336-point popovers anchored to buttons overlap by 136 points. The focused text field is under just one AXPopover. | The 703-point capture includes magenta and cyan pixels. Only the active popover accepted input. A switch of focused field invalidated the old observation. |
| Popover on a sheet | AXFocusedWindow still points to the sheet. The focused field descends through the popover, its anchor button and the sheet to the document. | Only the nested button fired. |
| Coincident popovers | Two AXPopovers have the same server frame. | Neither popover contributed controls or extended the owner capture. The sibling button still fired. |
| Floating utility | A separate non-modal panel at floating level | The utility and sibling accepted one press each while the utility remained visible. |

A document keeps its original frame for staleness checks. With 60 points
off the left edge, its 485-point visible capture still delivered a sheet
click. When a sibling held focus with two popovers open, the owner
refused input and the sibling remained actionable. The sibling also
accepted input with 65 windows.

The original 32-step parent check refused a button under 34 groups.
Since #194 the ancestry check uses the tree's 64-edge budget. The depth
probe now requires one press inside 34 groups. It then observes the button
again, exposes 34 more parent groups to AX and requires `AccessibilityCoverageLimited`
with no additional press.

The fixture logs button presses, text values and raw mouse, keyboard and
wheel events separately from dispatch. The omitted-point wheel uses the
daemon action interface because grouped MCP requires a selector. Raw
images and AX payloads stay in private guest evidence.

## Reference decisions

[Cua's exact-target checks](https://github.com/trycua/cua/blob/d44f3550701f4dc04322dcee43ba3e53089396fc/libs/cua-driver/rust/crates/platform-macos/src/ax/exact_target.rs)
illustrate why AXWindow alone cannot identify a sheet control. We bound
the AXParent walk and require a unique same-process server frame.
[Peekaboo's dialog handling](https://github.com/openclaw/Peekaboo/tree/61fe1417660c98f9dcb3eb3e93bb9089a50ccc87/Core/PeekabooAutomationKit/Sources/PeekabooAutomationKit/Services/UI)
informed the pre-action identity check. Its
[asymmetric capture fixture](https://github.com/openclaw/Peekaboo/tree/61fe1417660c98f9dcb3eb3e93bb9089a50ccc87/Apps/CLI/TestFixtures/ExactWindowCapture)
inspired the contrasting colors. Our fixture requires attached pixels
to appear in the owner's image. No private AX window-ID API is needed.
