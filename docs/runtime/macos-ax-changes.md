# Incremental macOS Accessibility reads

Call `MacosDesktopBackend::accessibility_changes(pid, window_id, base, target)`
with an already scoped process and window. Start with both options unset.
Keep a `sky_cua_macos::accessibility::Projection` for that window. Apply each
delta once and pass `projection.revision()` to the next call. If `apply` returns
false, request a reset with no base. A partial reset replaces the visible
projection, disables lookup and forces the next read to start over. Missing
controls in a partial result have unknown state.

Use `lookup(revision, identity)` against the accepted projection. The retained
AX object anchors each identity. A new process, sibling window, changed frame
or attachment, missing revision, or lost event breaks continuity. Rows and
cells and their descendants get fresh identities on rescan. Raw revisions
keep empty wrappers so a refresh can compare the actual child lists.
A one-shot snapshot omits those wrappers. Each index belongs only to its
own read. A reparent includes the full new row. Bounds are desktop points.
There is no backend reference.

Actions require a current one-shot observation and a live recipient check.
For a control inside a row, the full retained path must still match. Each
ancestor row needs a label and an identifier unique among its siblings at
capture and at commit. A changed label rejects a reused identifier.

Acting on a row itself also requires the same retained row, parent chain
and complete subtree (up to 32 nodes). The row must have a label. If the
app exposes a row identifier, it must be unique among peer rows. Without
an identifier, another row with the same title and description blocks the
action. These comparisons can reject a target but never locate a new one.
If the app silently reuses every exposed field and object, the change in
its backing model is undetectable.

The live path check permits eight ancestors and 32 children per parent
within 150 ms. Incomplete evidence, unidentifiable rows, cells and
collection containers prevent a retained descendant write. Physical
validation has 500 ms including queue time. For a row check, an in-flight
AX message can drain after expiry without authorizing input. Hit testing
follows AXParent up to the tree's default depth limit.

`dirty` reports hints in the base revision. Pass a known target to probe its
subtree even when the app sends no signal. When `refreshed` lists identities,
only those nodes were read again. Other rows are cached context. Require a
full walk for whole-window assertions by omitting the base. A structural
mismatch forces a full walk, as do attached surfaces and Chromium. A series
of targeted probes resyncs at least once per second on demand. The observer
uses one AX lane per process and retains one window per lane across up to
16 active processes. It expires after 30 seconds without a pull.

## Synthetic trace

The replay in `crates/sky-cua-ax/src/revision/tests.rs` uses object tokens, including two
different controls with the same label.

| Read | Preorder tokens | Result |
| --- | --- | --- |
| First | window, 7a, %, 7b, old | Reset |
| Reorder | window, %, 7b, 7a under 7b, new | Update %, update 7b, reparent 7a, insert new, remove old |
| Delayed first | original order | Reject without changing the view |
| Truncated | window, % | Partial reset, no confirmed removals |
| Recovery | full walk | Reset with new identities |

Use `just verify-macos-smokes ax-revisions` in the Sky Box adapter. Its
AppKit ledger records actual recipients. The live probe reports walker
round trips separately from end-to-end time, notification registration
failures, retained rows, callback-to-read latency and cleanup. Callback
delivery on the lane can follow the app change, so this interval excludes
time spent waiting for delivery. Run `observation`, `dialogs` and `cold` for
the ordinary one-shot path. The cold suite needs both guest engine inputs.
