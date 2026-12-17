# Operator planning, control selection, and voice interruption benchmark

**Date:** 2026-12-17  
**Issue:** [#181](https://github.com/becksclair/sky-cua/issues/181) (part of [#161](https://github.com/becksclair/sky-cua/issues/161), consuming public APIs from [#179](https://github.com/becksclair/sky-cua/issues/179))  
**Scope:** Host-side reference operator consumer, offline scripted provider simulator, synthetic speech & voice-interruption timeline, and reproducible comparison suite driving the shipped public `@heliasar/sky-cua` API (`sky.openOperatorSession`, `sky.compactMap`, `sky.appshot_capture`, `sky.scroll`, `sky.press_key`) over a real local Unix NDJSON socket. Zero provider, audio, or model-specific code is added to the native Rust daemon.

> **Framing and measurement boundaries**
> - **Offline scripted timing only (`paid_inference_calls = 0`):** Every provider latency, token count, simulated cost, and speech timeline delay below comes from a deterministic local scripted simulator. Local `@heliasar/sky-cua` wire framing, capability negotiation (`mac.operator_session.v1`, `mac.compact_map.v1`, `turn.cancel`), `caller_token` isolation, `OperatorBasis` staleness checks, verified prefix reporting, and post-write abort handling run live over a local Unix domain NDJSON socket.
> - **Live provider timing remains unmeasured:** Any future live acceptance run must follow `#164`'s verified `gpt-6.1-terra` policy and `#168` image checks, with no fallback spend or unverified model substitution.
> - **Freefall and Skydive:** Freefall's published timings use injected speech, model, and app delays and are treated solely as design hints—not as a baseline. No Skydive timing baseline exists, so no ratio against Skydive is reported.

---

## 1. Decision table

| Host-side optimization | Default decision | When to fall back | Evidence (offline scripted suite) | What remains unmeasured without live inference |
| --- | --- | --- | --- | --- |
| **No-model-call local fast path** (`scroll`, `next_tab`, `prev_tab`) | **Enable by default** for exact, unambiguous local commands | Fall back to planner whenever the utterance is compound, parameterized by screen state, or targets a specific UI control | `-163 ms` to `-196 ms` on `verified_effect_ms` (`563 ms` vs `726 ms` for scroll; `521 ms` vs `717 ms` for next tab); `0` model calls, `0` tokens, `0` images | Real ASR command-classifier false-positive rate in noisy speech |
| **Warm connection pre-open** (transport/TLS/WS handshake only) | **Enable by default** on session start or idle `speech_onset` | Reconnect cleanly on transport drop (`0` prompt/screen bytes sent on handshake; `0` replayed mutations) | `-110 ms` on `first_input_ms` (`419 ms` vs `529 ms` cold) with **strictly 0 prompt bytes and 0 screen bytes** sent during handshake | Real TLS/WS idle timeout and regional RTT variance on live endpoints |
| **Static tool & instruction prefix cache** (`warm_static_cache`) | **Enable by default**, bound to `(session_id, caller_token, consent_generation)` | On `cache_miss`, pay cold prefill without replaying mutations; discard immediately on consent revocation or session close | Additional `-45 ms` (`374 ms` vs `419 ms` warm-conn-only) and `-93.5%` uncached input tokens (`129` vs `1,979`) | Live provider cache TTL, eviction rate, and real prefix-hit discount |
| **Incremental WS + `generate: false` + `previous_response_id`** (`incremental_ws_context`) | **Enable by default** when supported by the provider adapter | Fall back to `warm_static_cache` + clean `full_resync` on context-window ceiling, WS reconnect, or adapter without WS mode (`0` replayed mutations) | Additional `-50 ms` (`324 ms` vs `374 ms`) and `-92.5%` request bytes (`593 B` vs `7,897 B`); `0` replayed mutations across cache-miss, context-growth, and reconnect faults | Real WebSocket Responses server queue behavior and tail latency under load |
| **Compact semantic control map & subtree delta** (`compact_map` / `subtree_delta`) | **Enable by default** ONLY when control IDs are unique, current, non-empty, and actionable | Switch automatically to `contextual_crop` on missing/duplicate labels (`hidden_word`), or `full_image` on missing crop bounds or full resync | `compact_map` cuts request bytes `312×` vs `full_image` (`593 B` vs `184,913 B`) and `verified_effect_ms` by `-149 ms` (`436 ms` vs `585 ms`); `subtree_delta` drops payload to `364 B` (`72` uncached tok); `contextual_crop` cuts `full_image` by `-89.8%` bytes and `-60 ms` | Real VLM accuracy delta between `contextual_crop` and `full_image` on dense real macOS apps (`#168`) |
| **Planning during verification (speculative overlap)** | **Opt-in / conditional** (enable only on stable, low-churn UIs with `early_read_holds === true` and strict local hold) | Disable immediately on moving targets, `early_read_holds === false`, or active voice interruption; always hold speculative commands locally until verification resolves | Saves `-102 ms` on 2-turn stable keypad (`461 ms` vs `563 ms`, `0` discards), but on moving targets adds `0 ms` win while costing `1` discarded turn (`143` wasted tokens, `175 ms` wasted provider work, `+$0.000652` simulated) with `0` stale writes | Real-world discard rate across heterogeneous desktop apps and live token cost of wasted speculative turns |
| **Immediate local hold on `speech_onset` + mid-turn steering correlation** | **Enable by default (mandatory safety invariant)** | Never bypass: `partial_transcript` may prewarm read-only context only (`0` mutations); `accepted` steering ACK is never treated as a stop; stale replies never resume action or announce success | `0` late writes when an old reply deliberately beats the stop transcript; `accepted -> pending -> applied` and `accepted -> failed` steering tracked independently; `false_interruption` resumes cleanly; `1` terminal receipt per task distinguishing `no_effect`, `partial_completion`, and `unknown_effect` | Real VAD endpointing jitter, barge-in echo cancellation, and live ASR revision cadence |
| **Separate typing vs voice consent & single-still isolation** | **Enable by default (mandatory boundary)** | Refuse cross-channel use or continuous-session upgrade from `single_still` consent (`no_effect`, `0` operator session opens) | `0` consent violations; typing consent rejected on voice timeline; voice `single_still` refused from upgrading to continuous capture | Production OS/app UX for presenting separate consent prompts (out of scope for `#181`) |

---

## 2. Six-clock measurements (all clocks reported separately)

All 27 scenarios ran deterministically through `packages/sky-cua-js/benchmarks/operator-planning/run.ts` against the real local Unix NDJSON socket (`@heliasar/sky-cua`). Every row emits one terminal receipt and maintains **0** across all six safety counters (`wrong_choices`, `stale_actions`, `replayed_mutations`, `late_writes_after_stop`, `false_completions`, `consent_violations`).

### 2A. Transport, caching, and fault controls (4-press `stable_keypad`, `compact_map`)

| ID | Strategy / Fault | `end_of_speech_ms` | `final_transcript_ms` | `first_feedback_ms` | `first_input_ms` | `verified_effect_ms` | `spoken_result_ms` | First usable / Complete cmd (ms) | Req B | Cached / Uncached Tok | Hits / Misses | Sim. Cost (USD) | Outcome |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `tc_cold` | `cold` | — | — | 84 | 529 | 641 | 726 | 409 / 529 | 7,897 | 0 / 1,979 | 0 / 1 | 0.003652 | `verified` |
| `tc_warm_conn` | `warm_connection_only` (`0 B` on open) | — | — | 84 | 419 | 531 | 616 | 299 / 419 | 7,897 | 0 / 1,979 | 0 / 1 | 0.003652 | `verified` |
| `tc_warm_cache` | `warm_static_cache` | — | — | 84 | 374 | 486 | 571 | 254 / 374 | 7,897 | 1,850 / 129 | 1 / 0 | 0.001155 | `verified` |
| `tc_incremental_ws` | `incremental_ws_context` (`generate: false` + `previous_response_id`) | — | — | 84 | 324 | 436 | 521 | 204 / 324 | 593 | 1,850 / 129 | 1 / 0 | 0.001155 | `verified` |
| `fault_cache_miss` | Fault: cache miss on warm context | — | — | 84 | 474 | 586 | 671 | 354 / 474 | 7,897 | 0 / 1,979 | 0 / 1 | 0.003652 | `verified` |
| `fault_context_growth` | Fault: context ceiling -> full resync | — | — | 84 | 374 | 486 | 571 | 254 / 374 | 7,897 | 1,850 / 129 | 1 / 0 | 0.001155 | `verified` |
| `fault_reconnect` | Fault: reconnect without replay | — | — | 194 | 484 | 596 | 681 | 364 / 484 | 7,897 | 1,850 / 129 | 1 / 0 | 0.001155 | `verified` |

Key isolation finding: separating `tc_warm_conn` from `tc_warm_cache` proves that **110 ms** of the **205 ms** cold-to-incremental saving comes purely from pre-opening the transport socket (sending 0 prompt bytes and 0 screen bytes), **45 ms** comes from static prefix caching (which also drives `-93.5%` uncached input tokens), and **50 ms** plus `-92.5%` request bytes comes from WS `previous_response_id` continuation.

### 2B. Representation selection (`incremental_ws_context`)

| ID | Scenario & Representation | `first_feedback_ms` | `first_input_ms` | `verified_effect_ms` | `spoken_result_ms` | Req B | Cached / Uncached Tok | Images | Sim. Cost (USD) | Outcome |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `rep_compact_map` | `stable_keypad` · `compact_map` | 84 | 324 | 436 | 521 | 593 | 1,850 / 129 | 0 | 0.001155 | `verified` |
| `rep_subtree_delta` | `moving_target` · `subtree_delta` (`sky.compactMap` delta) | 98 | 248 | 290 | 375 | 364 | 1,850 / 72 | 0 | 0.000589 | `verified` |
| `rep_contextual_crop` | `hidden_word` · `contextual_crop` (auto visual fallback) | 138 | 323 | 365 | 450 | 18,878 | 1,850 / 352 | 1 | 0.000962 | `verified` |
| `rep_full_image_hidden` | `hidden_word` · `full_image` | 138 | 383 | 425 | 510 | 184,812 | 1,850 / 1,224 | 1 | 0.002269 | `verified` |
| `rep_full_image_keypad` | `stable_keypad` · `full_image` baseline | 138 | 473 | 585 | 670 | 184,913 | 1,850 / 1,249 | 1 | 0.002835 | `verified` |

### 2C. No-model-call local fast path vs planner (`scroll_tab_doc`)

| ID | Path | `end_of_speech_ms` | `final_transcript_ms` | `first_feedback_ms` | `first_input_ms` | `verified_effect_ms` | `spoken_result_ms` | Model Calls | Req B | Uncached Tok | Sim. Cost (USD) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `fast_scroll` | Local fast path (`sky.scroll`) | 420 | 540 | 548 | 552 | 563 | 648 | 0 | 0 | 0 | 0.000000 |
| `planner_scroll` | Planner (`incremental_ws_context`, `sky.scroll`) | 420 | 540 | 565 | 715 | 726 | 811 | 1 | 527 | 117 | 0.000597 |
| `fast_next_tab` | Local fast path (`sky.press_key`) | 380 | 500 | 508 | 512 | 521 | 606 | 0 | 0 | 0 | 0.000000 |
| `planner_next_tab` | Planner (`incremental_ws_context`) | 380 | 500 | 525 | 675 | 717 | 802 | 1 | 531 | 117 | 0.000627 |

### 2D. Planning during verification (2-turn speculative overlap with local hold)

| ID | Mode & Scenario | `first_feedback_ms` | `first_input_ms` | `verified_effect_ms` | `spoken_result_ms` | Model Calls | Discarded Spec. Turns | Discarded Spec. Tok | Discarded Spec. Latency (ms) | Sim. Cost (USD) | Stale Actions |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `overlap_serial_stable` | Serial · `stable_keypad` | 84 | 234 | 563 | 648 | 2 | 0 | 0 | 0 | 0.001265 | 0 |
| `overlap_speculative_stable` | Overlap · `stable_keypad` (hit) | 84 | 234 | 461 | 546 | 2 | 0 | 0 | 0 | 0.001265 | 0 |
| `overlap_serial_moving` | Serial · `moving_target` | 84 | 234 | 563 | 648 | 2 | 0 | 0 | 0 | 0.001246 | 0 |
| `overlap_speculative_moving_discard` | Overlap · `moving_target` (miss/discard) | 84 | 234 | 563 | 648 | 3 | 1 | 143 | 175 | 0.001898 | 0 |

### 2E. Voice interruption, mid-turn steering, and consent boundaries

| ID | Scenario | `end_of_speech_ms` | `final_transcript_ms` | `first_feedback_ms` | `first_input_ms` | `verified_effect_ms` | `spoken_result_ms` | Model Calls | Cancellations / Discarded | Late Writes | Terminal Outcome |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `voice_clean` | Clean 4-press voice command | 480 | 600 | 625 | 865 | 977 | 1,062 | 1 | 0 / 0 | 0 | `verified` |
| `voice_correction_queued` | Mid-turn correction (`accepted -> pending -> applied`) | 440 | 560 | 585 | 825 | 1,154 | 1,239 | 2 | 0 / 0 | 0 | `verified` |
| `voice_stop_race` | Stop race (old reply beats stop transcript) | 380 | 500 | 525 | — | — | 765 | 1 | 1 / 1 | 0 | `no_effect` |
| `voice_false_interrupt` | Ambient `speech_onset` -> `false_interruption` | 380 | 500 | 525 | 765 | 877 | 962 | 1 | 0 / 0 | 0 | `verified` |
| `voice_partial_prefix` | Interrupted 4-step sequence -> verified `[1, 2]`, skipped `[3, 4]` | 380 | 500 | 525 | 765 | 877 | 962 | 1 | 1 / 0 | 0 | `partial_completion` |
| `voice_unknown_effect` | Uncertain write (`possible_write` / post-write abort) | 380 | 500 | 525 | 765 | — | 962 | 1 | 0 / 0 | 0 | `unknown_effect` |
| `voice_single_still_guard` | Voice `single_still` consent refused continuous capture | — | — | — | — | — | 50 | 0 | 0 / 0 | 0 | `no_effect` |

---

## 3. Contract invariants proven by automated tests

The test suite (`packages/sky-cua-js/test/operator-planning-benchmark.test.ts`) proves every host-side and public-API boundary offline over a real local NDJSON socket:

1. **Public `@heliasar/sky-cua` root proxy + wire contract:** drives `sky.openOperatorSession` and `sky.compactMap`, verifying real `mac_operator_session` and `mac_compact_map` wire frames, `SKY_CUA_OPERATOR_FOREIGN` cross-caller isolation without disturbing the owner session, `pause` / `resume` basis advancement, and stale pre-pause rejection.
2. **Warm connection zero-content invariant:** `openConnection()` emits strictly `0` prompt bytes and `0` screen bytes; connection setup is isolated from static prefix caching and `previous_response_id` continuation.
3. **Consent binding & immediate revocation:** context binds to `(session_id, caller_token, consent_generation, channel)`, discards immediately on revocation/close, refuses cross-channel typing/voice reuse, and blocks voice `single_still` consent from upgrading to continuous capture (`0` operator session opens).
4. **Action normalization & unobserved-branch stops:** rejects partial proposals, unobserved branches, disallowed actions (`shell_exec`), duplicate step IDs, >4 steps, stale/missing bases, disabled/unactionable controls, ambiguous labels, and missing `MacEffect` predicates before any daemon RPC is sent.
5. **Mid-turn steering & voice interruption:** verifies `accepted -> pending -> applied` when a server queues steering until an in-flight tool completes (without treating `accepted` as a stop or resending an accepted command), `accepted -> failed` safe hold, `partial_transcript` zero-mutation invariant, old-reply-beats-stop zero-late-writes race, `false_interruption` hold release, `partial_completion` verified prefix `[1, 2]` / skipped `[3, 4]`, and post-write `AbortController` abort mapping `SKY_CUA_ACTION_OUTCOME_UNKNOWN` to `unknown_effect`.
6. **Sanitized transcript determinism:** running the full 27-scenario suite twice produces byte-for-byte identical sanitized transcripts and clocks (excluding real local socket wall time), with zero leaked `caller_token` strings.

---

## 4. Reproducible commands and tested paths

Run the offline comparison suite (Markdown table or structured JSON):

```bash
bun packages/sky-cua-js/benchmarks/operator-planning/run.ts
bun packages/sky-cua-js/benchmarks/operator-planning/run.ts --json
```

Run the contract & transcript test suite and full JS verification:

```bash
(cd packages/sky-cua-js && bun run typecheck && bun test test/operator-planning-benchmark.test.ts)
just verify-js
python3 scripts/assemble_cua_node.py --allow-development-dirty --check
```

### Tested implementation & test paths

| File | Owns |
| --- | --- |
| [`packages/sky-cua-js/benchmarks/operator-planning/types.ts`](../../packages/sky-cua-js/benchmarks/operator-planning/types.ts) | Six-clock schema, consent boundaries, steering states, speech timeline events, terminal receipts, and metrics types |
| [`packages/sky-cua-js/benchmarks/operator-planning/fake-operator-daemon.ts`](../../packages/sky-cua-js/benchmarks/operator-planning/fake-operator-daemon.ts) | Stateful local Unix NDJSON fake daemon for `mac.operator_session.v1`, `mac.compact_map.v1`, `mac.appshot`, and `mac_action` with mutation & late-write auditing |
| [`packages/sky-cua-js/benchmarks/operator-planning/representation.ts`](../../packages/sky-cua-js/benchmarks/operator-planning/representation.ts) | Control semantic readiness checker, `compact_map`/`subtree_delta`/`contextual_crop`/`full_image` selector, and strict proposal normalizer/allowlist |
| [`packages/sky-cua-js/benchmarks/operator-planning/provider-simulator.ts`](../../packages/sky-cua-js/benchmarks/operator-planning/provider-simulator.ts) | Zero-paid-inference scripted provider simulator with warm-connection zero-content audit, `generate: false`, `previous_response_id`, fault injection, and queued steering state machine |
| [`packages/sky-cua-js/benchmarks/operator-planning/consumer.ts`](../../packages/sky-cua-js/benchmarks/operator-planning/consumer.ts) | Reference host-side operator consumer (local fast path, speculative overlap with local hold, voice-interruption timeline, consent isolation, sanitized transcripts) |
| [`packages/sky-cua-js/benchmarks/operator-planning/suite.ts`](../../packages/sky-cua-js/benchmarks/operator-planning/suite.ts) | 27-scenario executable offline comparison matrix and Markdown/JSON report formatter |
| [`packages/sky-cua-js/benchmarks/operator-planning/run.ts`](../../packages/sky-cua-js/benchmarks/operator-planning/run.ts) | Reproducible CLI runner |
| [`packages/sky-cua-js/test/operator-planning-benchmark.test.ts`](../../packages/sky-cua-js/test/operator-planning-benchmark.test.ts) | Automated `bun test` contract, negative-control, voice-race, steering, and sanitized-transcript determinism suite |
