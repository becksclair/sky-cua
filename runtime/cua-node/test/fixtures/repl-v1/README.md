# REPL transcript v1

The [December comparison](../../../contracts/2026-12-12.md) is the source
for these hand-transcribed synthetic cases. The app observations summarize
the standalone process and the wrapper with its JS banner disabled.
They are historical observations. CI runs only Sky. No private binary,
credentials, browser, trusted services or captured payloads are needed.

With the repository Node and Bun versions, run from the repository root

```sh
cd runtime/cua-node
bun install --frozen-lockfile
bun test test/fixtures/repl-v1
```

The normal JS gate includes all three checks. Discovery pins the source
and the [public contract](../../../contracts/repl.contract.json), including
descriptions and schemas. A and B run against separate host-mode kernels.
Requests use synthetic metadata, a temporary module root and a synthetic
PNG header. A missing output means empty content. Large text is represented
by its repeat count. Interrupt and cancellation arrive during a pending
cell. The built-host integration test separately exercises stdio framing.

When revising the contract, compare each discovery and sequence row with
its source, record upstream observations separately, and review Sky's
expected results before updating hashes with `shasum -a 256 contracts/2026-12-12.md contracts/repl.contract.json`.
Use a new fixture version for incompatible changes. To check drift, change
the expected last basename in sequence B from b to c locally. The third
test must fail. Restore the expected value and rerun.
