# macOS app-effect replay

Use this offline Sky Box suite to measure a correct action on an intended window.
The synthetic AppKit app changes its title in the target callback and writes an
atomic ledger. The evaluator checks the window and ordered controls on each step,
waits up to 500 ms after a successful reply for a missing hit, then checks again
150 ms after the trial. A later hit outside this observation window is unmeasured.
A successful tool response alone earns no credit.

## Pinned baseline

Preserve the **original** arm64 archive and private evidence. Rebuilding the same
source can change the bytes. A new measurement protocol needs its own series.

- Source `2180b9cedc6b126225a5046ea3ed0e9c30ee3b72` before cursor changes
- Archive SHA-256 `b1971482644f22596ed9c18177a67cfe46b7b14235787f3e90814e5b1984db37`
- Guest event SHA-256 `60da87fc84bc56ece1ad4fcc6e8bf013171b9f6573026ece7c52850205bb7e82`
- macOS 26.6.2 (25G83), 1440 × 900 points at 1×, 60 Hz, initial thermal state nominal
- Seed 162, image width cap 640, MCP element limit 1500, installed JS defaults,
  one client at a time, no planner, no daemon tracing

**Exploratory** warm keypad results in ms. Each row has three trials of four
ordinary clicks. Values are nearest-rank p50 / p95. The small sample cannot
establish tail latency. The first column starts at the first observation request.
The second starts at the first click request. Completion includes all observations
and verifications. The last column pairs the second metric by repetition before
taking quantiles.

| Client and mode | First effect | Submit to effect | Verified | Submit to effect minus hidden |
| --- | ---: | ---: | ---: | ---: |
| MCP plan, visible | 1543 / 1780 | 1432 / 1643 | 5742 / 6570 | +1231 / +1376 |
| MCP plan, hidden | 297 / 373 | 201 / 268 | 1205 / 1298 | reference |
| MCP plan, renderer unavailable | 329 / 345 | 217 / 227 | 1173 / 1232 | −40 / +39 |
| MCP plan, renderer stopped | 2210 / 2678 | 2077 / 2538 | 7076 / 7285 | +1889 / +2270 |
| MCP single, visible | 1140 / 1148 | 1041 / 1046 | 5670 / 5761 | — |
| JS plan, default | 283 / 315 | 193 / 222 | 1597 / 1617 | — |

Across all 27 attempts, 26 completed with 95 correct effects and the moved
target produced one expected stale refusal without a hit. The covered window
received the intended hit. Cue to correct effect was 2125 / 2314 ms (n=3).
The first click followed renderer resume in all three stalls. First-use
submit-to-effect was 508 ms visible, 223 hidden, 265 unavailable and 247 JS
(n=1 each). Cold here means the first sequence on a client after setup.
The JS client shares the default daemon. Its visible label describes the
configuration only. Display presentation, stop-to-release and model time
were unmeasured. The original guest stream predates stage and IPC counters.
Keep it as a reference and replay the identical archive for matched blocks.

## Run

Use the repository's configured Sky Box on an isolated guest with the existing
input, screen and accessibility grants. Keep one driver per guest. Set
`ARCHIVE` to an explicit local Darwin tarball. For example, from the checkout:

```sh
box="$HOME/.agents/skills/sky-box/scripts/sky-box"
MACOS_QA_SUITE=effects MACOS_QA_ARCHIVE="$ARCHIVE" \
  "$box" --wait 1200 test -- effects --repetitions 3
# EVIDENCE is the receipt's evidence directory, containing the guest evidence/ folder.
python3 scripts/effect_trace.py "$EVIDENCE/evidence/effects.jsonl"
# Reuse this lease for the batch, then release it with the ID from the receipt.
"$box" release --lease "$LEASE_ID"
```

The guest writes `effects.jsonl`, `summary.json`, `archive.json` and
`conditions.json`. Keep the broader evidence directory private. It includes
synthetic screenshots, client replies and service logs. Only the closed
event stream and its summary are for timing exchange. A failed trial stays
in the denominator. The suite expects exactly one moved refusal and no
other failures. If interrupted after scheduling, run the reader on the
partial stream to include unfinished attempts.

The plan arm selects a fixed sequence once. The single arm selects one command
at each observation. Both re-resolve against fresh observations, send ordinary
actions and verify each one. The navigation arm must read a random cue revealed
after the first click. The other controls move the window after observation,
cover it with an identical sibling, turn off the cursor, give the daemon a
missing renderer path or suspend the verified private renderer for one second
across the first submission. The seed fixes ordering, never the surprise cue.

Add `--trace-stages` for an instrumented archive. Compare a repeat of that
same archive with the flag omitted and read the two single reports side by side
to check overhead. The cross-archive command rejects different tracing settings. In an isolated nextest
process on an M5 Max (macOS 27.2.1, rustc 1.99.1, test profile), one million
disabled markers took 5.4 ms after initialization. The disabled path reads
the cached switch without taking timestamps, allocating or starting a writer.
This local microcheck is independent of the guest measurements. Add `--paired` to run
only the visible and hidden MCP keypad arms. For example, use
`--paired --repetitions 100 --trace-stages` for a warm within-build study.
Only make tail claims after at least 100 successful matched warm repetitions
per contrast. Four steps in a trial count as one repetition.

## Cross-archive template

Use the same checkout and inputs for all four calls. Set `OLD` to the pinned
archive and `NEW` to the candidate. Keep tracing off for both. Give subsequent
blocks new numbers. Save the four paths to the returned guest event streams
as `A0`, `B0`, `B1` and `A1`, respectively.

```sh
run_block() {
  MACOS_QA_SUITE=effects MACOS_QA_ARCHIVE="$1" \
    "$box" --wait 1200 test -- effects --block "$2" --repetitions 3
}
run_block "$OLD" 0
run_block "$NEW" 0
run_block "$NEW" 1
run_block "$OLD" 1
python3 scripts/effect_trace.py "$A0" "$A1" --candidate "$B0" "$B1"
"$box" release --lease "$LEASE_ID"
```

The reader checks the baseline digest, stable settings and thermal endpoints,
then matches by client, case, strategy, temperature, planner, mode, block
and repetition. Report both archive hashes, successes/attempts, failures by
cause and matched candidate minus baseline p50/p95 with n. Include the
within-build hidden contrast, cue latency, stall outcomes, late or lost
events, stop-to-release and display measurements separately. State missing
observations explicitly. Compare new local or compact strategies in separate
arms when available. No provider is invoked. Any future live measurements
need separate authorization, the verified Terra policy in #164 and the
image checks in #168.

## Event version 1

```json
{"v":1,"clock":"guest","run":4,"call":2,"obs":2,"step":2,"event":"effect","ns":8277340123}
```

Use opaque unsigned IDs and monotonic nanoseconds. An `attempt` header
declares the arm and pair before work starts. A step groups a fresh observation
and its call. Observation and submission have separate request brackets.
The serial harness owns a private socket and `SKY_CUA_EFFECT_TRACE` JSONL
file per daemon lifetime. It checks the peer before and after the batch.
It assigns synchronous markers to unique brackets on guest CLOCK_MONOTONIC
and binds delayed cursor events by the nonzero dispatch call within that file.
Never concatenate daemon files. A restart, ambiguous overlap, missing required
stage or unmatched cursor ID invalidates the measurement. The fixture clock
must fall within the command acknowledgment bracket. Host and provider
durations use only endpoints from the same clock. Never sum concurrent AX
and capture spans or add cursor waits to an already measured elapsed interval.

- `observe` through `observed` covers the read. `queue` marks lane admission,
  `ax_start/ax_end` one tree attempt, `cache_hit` a retained AX handle,
  `capture_start/frame` a usable frame, `encode_*` image encoding,
  `copy_*` artifact persistence and `barrier_*` overlay capture preparation
  including lock wait. Repeated queue entries are legal. Nested barrier
  markers invalidate a step.
  `ipc.bytes` counts both JSON bodies at the installed client boundary,
  excluding framing. No request text, keys, images or target identifiers enter
  the event stream.
- `command` marks a complete local decision. Optional `planner_send`,
  `first_output` and `command` on a planner clock describe simulated or
  measured planning separately. `submit/returned` bracket the action,
  `writer` marks write admission, `validation` service checks, `dispatch`
  backend invocation and `final_validation` the last physical route check.
  `callback` and `effect` come from AppKit. `verify` checks the ledger,
  `response` ends the replay and `finish` closes the late-hit check.
- `cursor_publish/present` measures submission to the renderer's presentation
  API. Optional `cursor_receive` and `cursor_draw` markers separate host
  receipt from drawable acquisition. Only an independent display observer can report the separate
  `pixel` event and `publish_to_pixel` elapsed time.
  Count `timeout` and `lost` even on otherwise successful trials.
  `stop/release` measures the last paired release after cancellation.
  `stall/resume` describes renderer suspension only. No absent metric is zero.
