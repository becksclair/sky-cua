# Browser control-plane runtime contract

## Endpoints

MCP clients send `ServiceRequest::Browser` with `BrowserRequestContext` over
ordinary Sky IPC. The service validates caller scope and request limits,
then admits work to `BrowserControlRuntime`. Status uses a bounded deadline.
Health advertises `browser_control.mode=browse`.

The Unix compatibility socket carries framed JSON-RPC for trusted JS callers.
The service derives the socket path unless `[browser_control].codex_socket_path`
or `SKY_CUA_CODEX_BROWSER_SOCKET_PATH` overrides it. An explicit path must
be absolute and distinct from service IPC. The environment takes precedence.
Set it in the JS host too. Check service diagnostics for bind failures.

`getInfo` returns `type: "extension"`, `id: "browse:<id>"`, metadata with
`provider: "browse"` and `skyCuaBridgeTransport: "opencode_browse"`, and the
effective commands. The client intersects the command surface with these
capabilities. The adapter handles tab methods and `browseCommand` within
the same scheduler as MCP. It rejects raw CDP.

The independent in-app browser is discovered through task pipes. It requires
an IAB identity and matching session. Its CDP operations are separate from
the external browser socket.

## Ownership and recovery

A caller's connection, session, turn, group and operation have different
lifetimes. Do not equate transport request IDs with durable operation IDs.
Queued cancellation can prevent dispatch. Detaching from dispatched work
cannot establish that a mutation did not run. Observe before retrying.
The [control plane](../features/unified-browser-bridge-control-plane.md)
shares lease and scheduling state across both service entry points.

See [profile setup](../features/opencode-browse.md), the [typed contract](../../crates/sky-cua-platform/src/model/browser_control.rs)
and [service implementation](../../crates/sky-cua-service/src/browser/control_plane/).
