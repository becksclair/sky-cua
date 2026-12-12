# Node REPL output

A successful cell can return an empty content array. Use `nodeRepl.write(value)`
for text and `await nodeRepl.emitImage(image)` for images. Console output also
appears in the result. A bare final expression contributes nothing.

The [MCP tests](../../runtime/cua-node/test/host-kernel.test.ts) exercise
these channels. See the [upstream comparison](../research/2026-07-node-repl-output-contract.md)
for compatibility evidence.
