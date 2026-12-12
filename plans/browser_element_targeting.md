# Deferred browser element resolution

[Signature matching](../docs/features/browser-mcp-tools.md) passed live
click, stale reference and type checks on 2026-07-08. Revisit only if
real pages frequently produce ambiguous or unresolved targets.

In `snapshot.rs`, capture a `backendNodeId` per element. The snapshot currently returns element data by value from a single `Runtime.evaluate`; obtaining `backendNodeId` requires the DOM domain. One approach: after enabling the DOM domain, use `DOM.getDocument` and `DOM.querySelectorAll` to get node ids for the same selector, or resolve each element object to a node via `DOM.requestNode` from a `Runtime.evaluate` that returns element handles. Encode the `backendNodeId` into the ref (a new ref version `"v": 2`). Keep decoding version-aware so old `v:1` refs still resolve by signature.

In `resolve.rs`, add a DOM-domain resolution path for `v:2` refs: `DOM.scrollIntoViewIfNeeded(backendNodeId)`, `DOM.getBoxModel(backendNodeId)` to get the current quad, compute the center, and hit-test as before. Fall back to the signature path if the node id is stale (the node was removed), so a re-rendered element still resolves.

Tests: fake-bridge tests for the DOM-domain sequence and the stale-node fallback. Live-smoke on a page that re-renders the target between observe and click, confirming the node-id path lands where the signature path previously reported `not_found`.

Acceptance: measurable reduction in unresolved/ambiguous outcomes on the target dynamic pages, with no regression to the `v:1` path.
