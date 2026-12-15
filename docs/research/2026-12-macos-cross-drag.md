# Dragging between two visible macOS applications

Use `desktop_pointer` with `operation: "drag_between"` or Darwin
`sky.drag_between`. This is a physical left-button drag. Expect pointer
movement, source activation and possible changes to window order. A successful
return means events were posted. Observe the receiver to verify the transfer.

## Authority and coordinates

1. On the same MCP connection, call `observe` with `surface: "desktop"`,
   `pid` and `window_id` for the source, then the destination. Use exact
   selectors. On Darwin JS, obtain the two `sky.get_app_state` observations
   with exact targets in the same kernel and session.
2. Use the source image for `from_x` and `from_y`. Use the destination image
   for `to_x` and `to_y`. Each pair is in its own model image pixels. Sky
   converts each point to signed desktop coordinates with its own transform.
3. Submit the operation once. For MCP the source fields sit at the top level.
   Each endpoint uses the AppShot ID and its action snapshot ID.

```json
{
  "operation": "drag_between",
  "pid": 42, "window_id": "34", "appshot_id": "a", "snapshot_id": "s1",
  "from_x": 120, "from_y": 80,
  "destination": {
    "pid": 43, "window_id": "35", "appshot_id": "b", "snapshot_id": "s2"
  },
  "to_x": 60, "to_y": 40
}
```

For JS pass the returned observation objects directly.

```js
await sky.drag_between({
  observation: source.observation, from_x: 120, from_y: 80,
  destination: receiver.observation, to_x: 60, to_y: 40
})
```

The service checks the last two captures in daemon order under the desktop
lock. Both must match the session and the Unix peer's process generation.
A new capture, even of the same window, invalidates the pair. A restart loses
both observations. Dispatch consumes both, including when a subsequent
physical guard fails. Ordinary actions retain the latest-only rule.

Both clients require `mac.drag_between.v1` on the dispatch connection.
`background_only: true` returns `SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE`
before claiming the pair. There is no fallback to another drag method.

## Delivery and interruption

Both windows must be visible, in different processes and free of ambiguous
or attached modal surfaces. Checks cover process generation, exact window,
frame, display layout, scale, accessibility scope and system hit at each
endpoint. Sky checks the straight path before activation, after activation,
after hover and while holding the button. Crossing uncovered desktop is
allowed. A third window or a gap between displays stops delivery.

On some displays the system cursor itself appears in the window list.
Sky ignores it only at the cursor level and only when the kernel identifies
its owner as the system WindowServer executable. An application panel at
that level still blocks the drag.

Once a press might have landed, interruption has an unknown outcome.
Sky stops extending the drag, attempts to cancel native tracking in the
original source process and posts one cleanup release. A disconnected
client cannot receive the result. Inspect both windows before doing
anything else. Never replay a drag automatically. Native applications can
change between a check and a posted event.

## Reproduction

The fixture creates separate AppKit source and receiver processes and
a decoy panel. Only the source gets a random token. The receiver reads
one dragging-pasteboard item in its drop callback. Its separate readback
must contain that token exactly once and the decoy must remain empty.
A rejected drag can still have a successful posting result.

Run the installed checks in the repository's isolated guest with a prepared
development archive.

```sh
MACOS_QA_SUITE=cross-drag MACOS_QA_ARCHIVE="$PWD/dist/sky-cua-darwin-arm64.tar.gz" \
  ~/.agents/skills/sky-box/scripts/sky-box --wait 1200 test -- cross-drag
```

The separate hardware check moves the physical pointer. Run it only during
a coordinated session with the two displays already connected. It expects
a 2× primary at x = 0 and a 1× display directly to its left at a negative
origin. It exercises both directions, a moved target and cancellation over
an accepting receiver. Each direction prints one JSON record with window
frames, scales, pointer coordinates, button transitions, event counts and
a token comparison. The token stays in the disposable fixture directory.
Use the absolute path to the matching installed client. The command
leaves display configuration and permissions alone.

```sh
PYTHONPATH=scripts UV_NO_SYNC=1 uv run python -m macos_qa.cross_drag --hardware --client /absolute/path/to/sky-cua-client
```

## Evidence

### Installed guest, one display

On macOS 26.6.2 with a 1440 × 900 display at 1×, the installed MCP client
started with the source in front. Independent window samples showed
unchanged foreground and order. The pointer moved from (540, 652) to
(900, 652). The installed Darwin JS call started with the receiver in
front. It brought the source forward, changed stacking order and ended at
the same point. Both calls reported the observed foreground and order
effects and left drop verification to the caller.

Each source logged one native session and one copy completion. For each
delivery the receiver logged one entry, one perform callback, one matching
item on independent readback and one pressed-to-released transition. The
reject zone ended the session without a copy despite successful event
posting. The decoy received nothing.

The installed suite also rejected a reversed or reused pair, another
client, intervening captures, moved endpoints, a popup over the receiver
and strict background input. There were no new drag callbacks or pointer
movement on the refusals.

Moving or closing the receiver during tracking, covering the old press
point with a menu-level decoy after receiver entry, cancelling over the
accepting zone, killing the client and closing its response reader each
cancelled the native session with one observed release and zero reads.
The covered-source case released at (368, 528), clear of the decoy at
(540, 652). Connected callers received `SKY_CUA_ACTION_OUTCOME_UNKNOWN`.
The two disconnected callers were checked by fixture state alone.

### Installed guest, virtual second display

Additional probes on macOS 26.6.2 placed a virtual 2× display to the
left of a 1× primary. In one session the installed service dragged from
x = 180 to −180 and back. Each direction delivered one matching item,
refused a stale destination before pressing and released once on
cancellation with zero reads. A separate application panel at the cursor
level blocked both directions before input even though the system
Accessibility hit test still saw the receiver.

Two more probes removed the virtual display after a native drag session
began, first with the source there and then with the receiver there.
The display controller observed the button still down when the output
disappeared. The receiver measured one release 56 ms and 51 ms later,
respectively. Both calls reported an unknown outcome. Neither receiver
nor decoy read an item.

### Mixed-scale hardware

The physical display check remains open under #146. It uses a 2× primary
and a 1× external display on the left.
