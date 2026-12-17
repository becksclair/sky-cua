# Video transport feasibility vs changed-region still-image previews

**Date:** 2026-12-17  
**Issue:** [#182](https://github.com/becksclair/sky-cua/issues/182) (part of [#161](https://github.com/becksclair/sky-cua/issues/161), baseline from [#175](https://github.com/becksclair/sky-cua/issues/175))  
**Decision:** **DEFER** real-time video transport (`VTCompressionSession` / WebRTC). Keep in-memory changed-region still-image previews (`sky_cua_capture::regions` + `RegionPreview` + `PreviewRouter`). No production transport dependency is added.

## Executive summary

Following issue #182's ordered decision gate:

1. **No eligible continuous-video consumer exists today.** Every target vision/planner endpoint (`gpt-6.1-terra` via Responses/Chat Completions, OpenAI Realtime `input_image`, Anthropic Claude Messages, Google Gemini Live `BidiGenerateContent`, MCP tool results) and every local Sky CUA consumer (`sky-cua-mcp`, `packages/sky-cua-js`, `sky-cua-model-client`, internal `operator` session, `Canvas`) consumes discrete still images (`WebP`/`JPEG`/`PNG`) or Accessibility semantics — not an H.264/HEVC/AV1 elementary video stream.
2. **Changed-region still images already beat or match what a video pipeline could deliver on the real bottleneck.** On synthetic `1440×900` (`1×`) and `2880×1800` (`2×`) desktop workloads, `Regions` (`WebP q85` effort 0) produces a verified decoded update in **0.81–1.21 ms** thread CPU at `1×` (**2.90–3.09 ms** at `2×`) and **0–1,770 B** for idle text, cursor/caret changes, small text edits, and newly revealed random targets. Even full-screen scrolling or first-frame reset stays at **44.5–55.7 ms** thread CPU in WebP (`233–267 KB`) or **15.0–22.8 ms** thread CPU in JPEG q85 (`454–526 KB`).
3. **The end-to-end computer-use bottleneck is not image encoding.** On the live macOS Sky Box guest (`2026-12-macos-changed-regions.md`, `2026-12-macos-window-preview.md`), dual AX ownership checks dominate preview read latency (`22–45 ms` p50), while tile hashing + copy (`0.70–0.90 ms`) and WebP patch encoding (`0.10–0.20 ms` for small UI updates) are negligible. In the four-action operator loop (`docs/features/operator-session.md`), AppKit settle (`~549 ms` median) and model planning dominate; attaching a continuous preview stream previously slowed still-window reads from `52.5 ms` to `113.4 ms` median and was removed.

Per #182 step 1 ("If there is no eligible consumer or the existing path already wins, record the reason, a measurable reopening trigger and stop here"), we stop before building a production or throwaway video transport and record measurable reopening triggers below.

---

## 1. Consumer receive-capability inventory (verified 2026-12-17)

| Consumer / Endpoint | Verified docs / source (2026-12-17) | Supported visual input formats | Continuous video stream input? | Frame timing, staleness & rate behavior | Privacy / transport constraints |
| --- | --- | --- | --- | --- | --- |
| **OpenAI `gpt-6.1-terra`** (Responses API / Chat Completions; Sky CUA acceptance model) | [`developers.openai.com/api/docs/models/gpt-6.1-terra`](https://developers.openai.com/api/docs/models/gpt-6.1-terra), [`images-vision`](https://developers.openai.com/api/docs/guides/images-vision) | Discrete `PNG`, `JPEG`, `WebP`, non-animated `GIF` (first frame only) via base64 data URL, `file_id`, or URL; `detail`: `low` (`512×512`), `high` (tiled), `auto` | **No** (text + still image input, text output; not served on Realtime endpoints) | Request/response per turn; caller drops stale frames before issuing a request | Outbound HTTPS; `WebP` halves upload bytes vs `JPEG` at matching quality |
| **OpenAI Realtime API** (`gpt-realtime`, WebRTC & WebSocket) | [`developers.openai.com/api/docs/guides/realtime`](https://developers.openai.com/api/docs/guides/realtime) | Audio via WebRTC media tracks / PCM16 / G.711; visual input as discrete `input_image` items via `conversation.item.create` over `oai-events` DataChannel or WebSocket | **No** native continuous video planner track for `gpt-6.1-terra`; Realtime image injection uses discrete still snapshots | Event-driven discrete image turns; no server-side H.264/HEVC planner decode guarantees | WebRTC audio/peer reservation and off-device media require separate review (#182 step 3) |
| **Anthropic Claude Messages API** | [`platform.claude.com/docs/en/build-with-claude/vision`](https://platform.claude.com/docs/en/build-with-claude/vision) | Discrete `JPEG`, `PNG`, `WebP`, non-animated `GIF` (first frame only) via base64, URL, or Files API (`file_id`); up to `8000×8000 px`, `10 MB` direct API | **No** (no video file or real-time video stream input; video requires client-side frame extraction to images) | Request/response per turn; caller controls freshness and frame dropping | Outbound HTTPS; `1440×900` stays below recommended `1568 px` long-edge scaling cap |
| **Google Gemini Live API** (`BidiGenerateContent` WebSocket) & `generateContent` | [`aistudio.google.com/docs/live-api`](https://aistudio.google.com/docs/live-api) | Live API: discrete `image/jpeg` or `image/png` blobs in `realtimeInput.video` JSON messages (recommended `1 FPS`, `768×768`). `generateContent`: offline video files (`MP4`/`WebM`) sampled at `1 FPS` | **No** low-latency elementary H.264/HEVC/AV1 stream on Live API; wire format is base64 still image frames | Live API targets ~`1 FPS` image frames; higher rates add token load and throttling | Outbound WSS; sending continuous video frames increases unprompted token burn and exposure surface |
| **Model Context Protocol (MCP)** tool results | [`modelcontextprotocol.io/specification/2025-11-25/server/tools`](https://modelcontextprotocol.io/specification/2025-11-25/server/tools) | `text`, `image` (base64 + `mimeType`), `audio`, `resource_link`, `resource` | **No** video content block or media stream primitive | Synchronous per-tool-call response | Local stdio / socket; base64 inline overhead is `~0.06–0.09 ms` for `267 KB` (`region_costs`) |
| **`sky-cua-mcp`** (local MCP server) | `crates/sky-cua-mcp/src/mcp_tools.rs`, `crates/sky-cua-mcp/src/mcp_tools/post_action.rs` | Base64 `image` blocks (`image/webp`, `image/jpeg`, `image/png`) + private `inspection_image_path` | **No** | On-demand per tool call; rejects stale AppShots | Private runtime dir (`0700`/`0600`), 1-hour artifact TTL |
| **`packages/sky-cua-js`** (`@heliasar/sky-cua`) | `packages/sky-cua-js/src/screenshot.ts` | Strictly validates `mime_type === "image/webp"` (`bytes_base64` / `data_url`) | **No** | Synchronous `get_screenshot` / `mac_appshot` RPC | Local socket to daemon; fails closed on non-WebP |
| **`sky-cua-model-client`** | `crates/sky-cua-model-client/src/lib.rs` | Synchronous HTTP JSON (`ureq::Agent`), bounded response bytes | **No** | Request/response with global timeout | No WebSocket/WebRTC runtime; strips credentials from errors |
| **Internal `operator` daemon session** | `crates/sky-cua-service/src/daemon/operator/contract.rs`, `docs/features/operator-session.md` | Line-delimited JSON (`<= 64 KiB/msg`): `ControlMap` (AX semantics) + `appshot_id`/`snapshot_id` | **No** (no pixel stream; live preview was tested and removed because it added `+61 ms` median to still reads) | Strict `Basis { observation, intent, control }` staleness rejection | Local-only; `Consent` isolated from planner; HID local takeover guard |
| **`RegionPreview` + `PreviewRouter` + `Canvas`** (#175 / #176) | `crates/sky-cua-capture/src/regions.rs`, `crates/sky-cua-macos/src/capture/preview/` | Pull-based in-memory `Unchanged`, `Patches` (<=8), `Crop`, `Thumbnail` (`<=320×200`), `Full` (`<=1440×900`) in `WebP` or `JPEG` | **No** (still-image delta/crop stream) | Single replaceable slot (`Latest`); `250 ms` hard freshness cap; `30 fps` active / `2 fps` idle downshift; `5 s` idle expiry | Zero disk writes; zero retained pixels in tracker (`10–82 KiB` hashes); read-only (`PreviewAuthority::ReadOnlyPrimary`) |

### Where the bottleneck actually sits today

Tracing `capture → transform → encode → decode/usable input → plan → verify`:

1. **One-shot saved path (`prepare_model_capture`) vs #175 in-memory `Regions`:**
   - One-shot capture (`region_costs` on this host): `1×` resize + WebP effort-4 encode + disk write takes **62.14 / 65.28 ms** wall p50/p95 (`61.70 / 64.52 ms` CPU); `2×` takes **108.60 / 114.63 ms** wall (`107.28 / 114.33 ms` CPU). In the separate `encoder_effort` sweep, Lanczos3 downscale alone takes `57.3 ms` CPU at `2×` and effort-4 WebP takes `71.7 ms` CPU (non-additive across separate loops).
   - Replacing Lanczos3 + effort-4 + disk I/O with #175's area-average + effort-0 WebP + tile-hash change detection cuts unchanged/small-edit local processing to **0.8–3.1 ms** CPU and full-frame resets to **24–32 ms** encode CPU.
2. **Live macOS preview path (`RegionPreview` in Sky Box guest, `2026-12-macos-changed-regions.md`):**
   - `Read` (including dual AX ownership validation before and after pixel borrow): **22.0–44.8 ms** p50 (**27.8–61.7 ms** p95).
   - `Compare and copy`: **0.70–0.90 ms** p50 (**0.78–1.82 ms** p95).
   - `Encode` (WebP effort 0): **0.10–0.20 ms** p50 for caret, word, mark, and sparse updates (`98–506 B`); **1.12 ms** p50 for animated motion (`12.3 KB`); **18.47 ms** p50 (`219 KB`) only for full-window scroll.
   - `Age` (presentation to delivery): **28.6–51.3 ms** p50 (**61.8–96.0 ms** p95), well inside the `250 ms` freshness cap.
3. **End-to-end operator loop (`docs/features/operator-session.md`, `#161`):**
   - Four verified actions take **1,144–1,247 ms** median in the guest trial (`a0ec5017` / `4975d51e` / `28bf7ead`), dominated by AppKit settle (`~549 ms` median) and recorded model planning delays (`~550–700 ms`, replayed without live inference). Even shaving `20 ms` off full-scroll image encode cannot change user-perceived immediacy while no model accepts video and AX/settle/inference dominate by 25–50×.

---

## 2. Best still-image & changed-region baseline (measured 2026-12-17)

### Test environment and method

- **Host:** Apple M5 Max (18 CPU cores, 40 GPU cores, 128 GiB RAM), macOS 27.2.1 (`26B131`), 1-minute load average `9.20` during measurement. Because the host was shared with concurrent workloads, **thread CPU (`CLOCK_THREAD_CPUTIME_ID`)** is the primary apples-to-apples metric; both wall and thread CPU p50/p95 are reported.
- **Workload:** Synthetic deterministic `1440×900` point document (`crates/sky-cua-capture/src/regions/fixture.rs`) at `1×` (`1440×900 px`) and `2×` (`2880×1800 px`), 40 runs per row, release profile (`video_transport_baseline`). No real display content is captured or stored.
- **Workloads covered (#182 mix):**
  - `reset/first-frame`: cold `Regions::new` + `Canvas::default()` (`None` revision → `Full` + `Canvas::apply`).
  - `idle_text`: identical frame (`Unchanged`, 0 encoded bytes).
  - `caret`: blinking 2×18 pt text cursor (`Patches` / `Crop`).
  - `small_digit` & `small_word`: single-digit and 6-letter small-text mutations.
  - `motion`: `200×200` pt animated block (`400` changing `10×10` cells per step).
  - `scroll`: document body scrolled `36` lines per step.
  - `random_target`: newly revealed `56×28` pt contrasting UI target placed at a deterministic pseudo-random `(x, y)` coordinate per run, verified post-decode by `target_visible()`.
- **Correctness:** **0 visible/readback errors** across all `1,760` measured iterations (`44` rows × `40` runs: `160` reset `read_mark` checksum verifications, `320` `random_target` `target_visible()` pixel checks, `160` `idle_text` `Body::Unchanged` checks, and `1,120` `Canvas::apply` / standalone image decodes with header and decoded dimension validation).

### 2A. Default WebP (`q85`, effort 0) — `1×` (`1440×900` px)

| Workload | Mode | Update body | Copied B (p50/p95) | Encoded B (p50/p95) | Total Wall p50/p95 (ms) | Total CPU p50/p95 (ms) | Prep / Enc / Dec CPU p50 (ms) | Retained B |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `reset/first-frame` | Composite | `Full` | 3,888,000 | 267,282 | 63.42 / 171.25 | **53.43 / 55.91** | 1.18 / 26.32 / 26.22 | 10,440 |
| `idle_text` | Composite | `Unchanged` | 0 / 0 | 0 / 0 | 0.86 / 1.13 | **0.81 / 1.03** | 0.81 / 0.00 / 0.00 | 10,440 |
| `caret` | Composite | `Patches` (1) | 3,072 / 3,072 | 618 / 618 | 0.89 / 1.17 | **0.88 / 1.08** | 0.77 / 0.07 / 0.04 | 20,880 |
| `small_digit` | Composite | `Patches` (1) | 3,072 / 3,072 | 174 / 196 | 1.08 / 1.75 | **1.00 / 1.24** | 0.88 / 0.08 / 0.03 | 20,880 |
| `small_word` | Composite | `Patches` (1) | 6,144 / 6,144 | 508 / 584 | 1.02 / 1.30 | **1.00 / 1.29** | 0.82 / 0.12 / 0.06 | 20,880 |
| `motion` | Composite | `Patches` (1) | 150,528 / 150,528 | 11,780 / 12,036 | 3.11 / 3.42 | **3.01 / 3.29** | 0.81 / 1.17 / 1.02 | 20,880 |
| `scroll` | Composite | `Patches` (1) | 2,995,200 / 2,995,200 | 233,398 / 235,892 | 46.66 / 50.80 | **44.52 / 46.02** | 0.90 / 21.31 / 22.18 | 20,880 |
| `random_target` | Composite | `Patches` (1) | 18,432 / 18,432 | 1,770 / 2,412 | 1.25 / 2.83 | **1.21 / 1.57** | 0.78 / 0.24 / 0.15 | 20,880 |
| `idle_text` | Standalone | `Unchanged` | 0 / 0 | 0 / 0 | 1.01 / 1.82 | **0.83 / 1.05** | 0.83 / 0.00 / 0.00 | 10,440 |
| `caret` | Standalone | `Crop` | 230,400 / 230,400 | 23,232 / 23,232 | 4.36 / 31.56 | **4.04 / 4.36** | 1.09 / 1.56 / 1.41 | 20,880 |
| `small_digit` | Standalone | `Crop` | 230,400 / 230,400 | 13,262 / 13,276 | 4.72 / 41.64 | **3.89 / 4.27** | 1.08 / 1.49 / 1.36 | 20,880 |
| `small_word` | Standalone | `Crop` | 230,400 / 230,400 | 12,326 / 12,410 | 5.13 / 47.14 | **3.84 / 4.09** | 1.07 / 1.44 / 1.32 | 20,880 |
| `motion` | Standalone | `Crop` | 307,200 / 307,200 | 25,294 / 25,572 | 6.97 / 42.41 | **5.61 / 6.02** | 1.13 / 2.49 / 2.01 | 20,880 |
| `scroll` | Standalone | `Full` | 3,888,000 / 3,888,000 | 266,184 / 268,658 | 139.71 / 297.97 | **54.62 / 56.10** | 1.23 / 26.62 / 26.52 | 20,880 |
| `random_target` | Standalone | `Crop` | 230,400 / 230,400 | 19,402 / 20,228 | 4.54 / 4.76 | **4.46 / 4.69** | 0.92 / 1.79 / 1.76 | 20,880 |

### 2B. Default WebP (`q85`, effort 0) — `2×` Retina (`2880×1800` px → `1440×900` model bounds)

| Workload | Mode | Update body | Copied B (p50/p95) | Encoded B (p50/p95) | Total Wall p50/p95 (ms) | Total CPU p50/p95 (ms) | Prep / Enc / Dec CPU p50 (ms) | Retained B |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `reset/first-frame` | Composite | `Full` | 3,888,000 | 267,282 | 56.50 / 59.41 | **55.69 / 57.73** | 7.17 / 24.41 / 24.06 | 41,040 |
| `idle_text` | Composite | `Unchanged` | 0 / 0 | 0 / 0 | 2.98 / 3.34 | **2.90 / 3.30** | 2.90 / 0.00 / 0.00 | 41,040 |
| `caret` | Composite | `Patches` (1) | 1,536 / 1,536 | 404 / 404 | 2.99 / 3.61 | **2.96 / 3.27** | 2.87 / 0.06 / 0.03 | 82,080 |
| `small_digit` | Composite | `Patches` (1) | 1,536 / 1,536 | 172 / 212 | 2.93 / 3.94 | **2.91 / 3.89** | 2.82 / 0.07 / 0.03 | 82,080 |
| `small_word` | Composite | `Patches` (1) | 6,144 / 6,144 | 508 / 584 | 2.97 / 3.07 | **2.96 / 3.07** | 2.79 / 0.11 / 0.05 | 82,080 |
| `motion` | Composite | `Patches` (1) | 129,792 / 129,792 | 9,488 / 9,652 | 4.60 / 4.84 | **4.59 / 4.75** | 2.97 / 0.91 / 0.71 | 82,080 |
| `scroll` | Composite | `Patches` (1) | 2,935,296 / 2,935,296 | 233,094 / 235,556 | 45.46 / 47.54 | **45.05 / 46.68** | 5.74 / 19.25 / 19.91 | 82,080 |
| `random_target` | Composite | `Patches` (1) | 9,216 / 11,520 | 1,126 / 1,628 | 3.10 / 3.46 | **3.09 / 3.32** | 2.82 / 0.16 / 0.09 | 82,080 |
| `idle_text` | Standalone | `Unchanged` | 0 / 0 | 0 / 0 | 2.77 / 3.09 | **2.77 / 2.96** | 2.76 / 0.00 / 0.00 | 41,040 |
| `caret` | Standalone | `Crop` | 921,600 / 921,600 | 32,678 / 32,678 | 8.64 / 9.08 | **8.60 / 8.87** | 2.90 / 3.23 / 2.43 | 82,080 |
| `small_digit` | Standalone | `Crop` | 921,600 / 921,600 | 18,830 / 18,854 | 8.81 / 9.79 | **8.70 / 9.47** | 2.98 / 3.24 / 2.45 | 82,080 |
| `small_word` | Standalone | `Crop` | 921,600 / 921,600 | 17,234 / 17,330 | 8.41 / 9.25 | **8.31 / 8.92** | 2.95 / 3.08 / 2.28 | 82,080 |
| `motion` | Standalone | `Crop` | 1,167,360 / 1,167,360 | 31,476 / 31,724 | 10.81 / 11.42 | **10.77 / 11.15** | 2.97 / 4.73 / 3.08 | 82,080 |
| `scroll` | Standalone | `Full` | 3,888,000 / 3,888,000 | 266,184 / 268,658 | 54.98 / 57.80 | **53.77 / 56.36** | 7.00 / 23.47 / 23.21 | 82,080 |
| `random_target` | Standalone | `Crop` | 921,600 / 921,600 | 26,390 / 27,536 | 10.17 / 10.77 | **10.10 / 10.60** | 2.93 / 3.94 / 3.21 | 82,080 |

### 2C. JPEG (`q85`) still-image control — latency vs byte tradeoff

| Scale | Workload | Mode | Encoded B (p50/p95) | vs WebP bytes | Total Wall p50/p95 (ms) | Total CPU p50/p95 (ms) | Prep / Enc / Dec CPU p50 (ms) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| `1×` | `reset/first-frame` | Composite (`Full`) | 526,406 | 1.97× | 20.67 / 28.36 | **19.27 / 21.31** | 1.22 / 12.26 / 6.04 |
| `1×` | `caret` | Composite (`Patches`) | 1,151 / 1,151 | 1.86× | 1.07 / 1.24 | **1.00 / 1.10** | 0.94 / 0.02 / 0.03 |
| `1×` | `random_target` | Composite (`Patches`) | 3,660 / 4,504 | 2.07× | 0.94 / 1.20 | **0.91 / 1.20** | 0.77 / 0.07 / 0.07 |
| `1×` | `scroll` | Composite (`Patches`) | 454,303 / 458,343 | 1.95× | 15.24 / 16.40 | **15.02 / 16.11** | 0.88 / 8.38 / 5.67 |
| `1×` | `caret` | Standalone (`Crop`) | 24,185 / 24,185 | 1.04× | 1.63 / 2.14 | **1.61 / 1.92** | 0.76 / 0.56 / 0.29 |
| `1×` | `random_target` | Standalone (`Crop`) | 36,782 / 38,515 | 1.90× | 1.85 / 2.01 | **1.83 / 1.97** | 0.76 / 0.67 / 0.40 |
| `1×` | `scroll` | Standalone (`Full`) | 524,449 / 528,427 | 1.97× | 16.86 / 18.37 | **16.74 / 17.71** | 0.90 / 10.34 / 5.50 |
| `2×` | `reset/first-frame` | Composite (`Full`) | 526,406 | 1.97× | 23.17 / 24.61 | **22.75 / 23.92** | 7.00 / 10.28 / 5.46 |
| `2×` | `caret` | Composite (`Patches`) | 899 / 899 | 2.23× | 2.94 / 3.54 | **2.93 / 3.37** | 2.90 / 0.01 / 0.03 |
| `2×` | `random_target` | Composite (`Patches`) | 2,585 / 3,207 | 2.30× | 2.91 / 3.05 | **2.89 / 3.02** | 2.80 / 0.04 / 0.05 |
| `2×` | `scroll` | Composite (`Patches`) | 453,757 / 457,797 | 1.95× | 18.98 / 19.51 | **18.89 / 19.30** | 5.82 / 7.74 / 5.29 |
| `2×` | `caret` | Standalone (`Crop`) | 52,113 / 52,113 | 1.59× | 5.25 / 5.51 | **5.25 / 5.36** | 2.96 / 1.64 / 0.63 |
| `2×` | `random_target` | Standalone (`Crop`) | 75,724 / 78,698 | 2.87× | 5.45 / 5.78 | **5.43 / 5.70** | 2.88 / 1.75 / 0.81 |
| `2×` | `scroll` | Standalone (`Full`) | 524,449 / 528,427 | 1.97× | 21.53 / 23.09 | **21.46 / 22.56** | 6.64 / 9.65 / 5.15 |

**Key baseline takeaway:** Even on worst-case full-frame resets and full-window scrolling, **existing still-image options already span the latency/bandwidth Pareto frontier**:
- **Remote model uploads (bandwidth-bound):** Default `WebP q85` effort 0 (`267 KB` full, `0.4–2.4 KB` patches, `12–33 KB` standalone crops, `41.34 dB` PSNR).
- **Local IPC / high-churn scroll compositing (CPU-bound):** Already-supported `SKY_CUA_MODEL_SCREENSHOT_FORMAT=jpeg` (`q85`) cuts full-frame encode+decode CPU by **2.4–3.3×** (`15–23 ms` total CPU vs `45–56 ms` in WebP, because `zune-jpeg` decodes in `~5.5 ms` vs pure-Rust `image-webp` in `~24–26 ms`) at `~1.95×` bytes, with zero new dependencies.

### 2D. Memory, retained state, and cancellation / disconnect bounds

- **Tracker steady-state memory (`Regions::retained_bytes()`):** At most two keyed 32×32-pixel tile-hash vectors and **zero pixels, surfaces, or encoded images**:
  - `1×` (`1440×900`): `10,440 B` (1 baseline) to `20,880 B` (2 baselines during unconfirmed delivery).
  - `2×` (`2880×1800`): `41,040 B` (1 baseline) to `82,080 B` (2 baselines).
- **Peak transient memory during encode + composite:**
  - `Draft::copied_bytes()`: `0 B` (idle), `1.5–18.4 KB` (small patches), up to `3,888,000 B` (`3.71 MiB`) for a full `1440×900` RGB frame.
  - `Canvas` decoded RGB buffer (composite subscribers only): `3,888,000 B` (`3.71 MiB`); `0 B` for standalone model consumers.
  - Live macOS Sky Box process footprint (`2026-12-macos-changed-regions.md`): stayed near `35 MB` RSS, `5–8%` of one core for normal UI traces and `51%` during continuous scrolling, with `0` file bytes written.
- **Cancellation, disconnect, and loss:** Proven in `crates/sky-cua-capture/src/regions/tests.rs` (`cancellation_publishes_nothing_and_stops_between_images`) and `crates/sky-cua-macos/src/capture/preview/regions/tests.rs` (`losing_the_share_during_encoding_discards_the_update`, `a_slow_encoder_never_delivers_an_old_frame`, `an_abandoned_call_keeps_the_only_encoder_until_it_notices`):
  - Revocation or disconnect stops between patch images, publishes nothing, and clears retained tile hashes to `0 B`.
  - A frame exceeding `MAX_AGE` (`250 ms`) after encoding is discarded as `Status::Stale`.
  - A dropped update never corrupts `Canvas` (`Mismatch::Parent` triggers a clean `Full` reset on the next request without protocol renegotiation or IDR/keyframe waiting).

### 2E. Where preparation or frame dropping helps today

| Mechanism | Already implemented? | Measured / documented effect today |
| --- | --- | --- |
| **Single-slot latest-frame replacement (`Latest::push`)** | Yes (`crates/sky-cua-macos/src/capture/preview/latest.rs`) | Slow readers skip superseded frames automatically (Sky Box probe: `2,008` accepted, `188` reads, `1,820` dropped without backpressure stalling `SCStream`). |
| **Hard `250 ms` freshness fence (`MAX_AGE`)** | Yes (`latest.rs`, `regions.rs`) | Prevents queued/slow encodes from delivering stale pixels as fresh evidence. |
| **Tile-hash unchanged suppression (`Regions::prepare`)** | Yes (`regions.rs`) | Eliminates 100% of encode/decode/transfer work on idle screens (`0 B`, `0.81 ms` CPU at `1×`, `2.90 ms` at `2×`). |
| **Effort-0 WebP + area-average downscale** | Yes (`regions.rs`, `render.rs`) | Cuts `2×` full-frame prep+encode from `107 ms` CPU (one-shot Lanczos3 + effort 4) to `31.6 ms` CPU (`3.4×` faster) while preserving patch/full pixel phase. |
| **Idle FPS downshift (`30 → 2 fps` after `1 s`) & `5 s` idle expiry** | Yes (`PreviewRouter`) | Cuts 3-display encodes from `72 → 15` and thread CPU from `305.6 → 60.1 ms` (`2026-12-macos-display-routing.md`). |
| **Skip live preview for still-window operator reads** | Yes (`docs/features/operator-session.md`) | Avoids `+61 ms` median overhead on still reads (`52.5 ms` vs `113.4 ms`). |
| **Optional `JPEG q85` for local composite viewers** | Config exists (`SKY_CUA_MODEL_SCREENSHOT_FORMAT=jpeg`) | Cuts local full-scroll/reset encode+decode CPU by `2.4–3.3×` (`15–23 ms` vs `45–56 ms`) when bandwidth is local IPC rather than WAN model upload. |
| **Native `VTPixelTransferSession` / Core Image / Accelerate scaling** | Evaluated & rejected in #175 (`RegionTransfer.swift`) | Saves only `3–4 ms` on a complete `2×` update and `0 ms` on small patches, while retaining a `5.2 MB` output buffer (or causing up to 31-level patch-seam errors in Accelerate). |

---

## 3. Local VideoToolbox & transport feasibility (on-paper evaluation)

### Host hardware encoder inventory (`VTCopyVideoEncoderList`, 2026-12-17)

Queried directly on this Apple M5 Max (`macOS 27.2.1`):

- **Hardware-accelerated encoders (`hw=1`):**
  - `H.264`: `com.apple.videotoolbox.videoencoder.ave.avc` (with SW fallback `com.apple.videotoolbox.videoencoder.h264`)
  - `HEVC`: `com.apple.videotoolbox.videoencoder.ave.hevc` (with SW fallback `com.apple.videotoolbox.videoencoder.hevc.vcp`)
  - `JPEG`: `com.apple.videotoolbox.videoencoder.jpeg.ajpeg` (with SW fallback `com.apple.videotoolbox.videoencoder.jpeg`)
  - `ProRes` (`422` / `422 HQ` / `422 LT` / `422 Proxy` / `4444` / `4444 XQ`) and `Depth`/`Disparity`/`Muxed Alpha` HEVC
- **Not available in hardware:** **No AV1 or VP9 hardware encoder** is exposed by `VTCopyVideoEncoderList` on this host.

### Why `VTCompressionSession` + video transport loses to #175 today

1. **No consumer saves a decode hop.** Every current model API expects discrete still images (`WebP`/`JPEG`/`PNG`). Encoding H.264/HEVC with `VTCompressionSession` only to decode it back into RGB and re-encode a still image before calling the model adds latency, memory, and generational loss.
2. **Warm-up and reset cost.** Calling `VTCompressionSessionPrepareToEncodeFrames` pre-allocates hardware pipeline state, and real-time low-latency operation requires `kVTCompressionPropertyKey_RealTime = true` and `kVTCompressionPropertyKey_AllowFrameReordering = false` (disabling B-frames). Every window resize, scale change, or generation reset invalidates the compression session or requires a forced IDR (`kVTEncodeFrameOptionKey_ForceKeyFrame`, which Apple documents as best-effort and not guaranteed on every frame). By contrast, `Regions` has **zero session warm-up** and resets deterministically in one `Full` image on the very next frame.
3. **Color-space & small-text fidelity risk.** Hardware H.264/HEVC real-time encoding typically converts `32BGRA` (`SCStream`) to 8-bit `4:2:0` (`NV12`), halving chroma resolution horizontally and vertically. Small anti-aliased UI text, 1-pixel carets, colored syntax tokens, and subpixel focus rings suffer chroma bleed unless `4:4:4` (higher bitrate, poor universal decoder support) is negotiated. Still `WebP`/`JPEG` patches keep exact `Regions` bounds and `41.3 dB` PSNR (`0.42`-level worst-tile excess in Sky Box).
4. **Memory & state footprint.** A stateful video codec maintains a decoded picture buffer (DPB) and reference surfaces on both encoder and decoder (`>= 10–25 MB` of pixel buffers for `1440×900`–`2880×1800`), whereas `Regions` retains only `10–82 KiB` of keyed tile hashes and `0` pixel buffers between frames.
5. **Transport & operational complexity.** Adding WebRTC or a custom video data channel requires ICE/SDP signaling, congestion control, PLI/FIR keyframe recovery, pacing/jitter buffers, and a separate high-priority control channel — none of which is justified while local pull-based `RegionPreview` + `PreviewRouter` already enforces bounded latest-frame delivery, backpressure (single encoder semaphore), instant cancellation, and a separate local control/takeover path. Audio, peer reservation, third-party WebRTC SDK adoption, new endpoints, and off-device streaming remain out of scope without a separate reviewed proposal.

---

## 4. Non-negotiable scope & security invariants (for current previews and any future video transport)

Any future video transport that reopens this decision **must** preserve every invariant currently enforced by `RegionPreview`, `PreviewRouter`, `PreviewAuthority`, and the operator session:

| Invariant | Current enforcement in Sky CUA | Mandatory rule for any future video transport |
| --- | --- | --- |
| **Exact-window scope** | `SCContentFilter` single-window filter (macOS 14.2+, child windows disabled), `ShareKind::Window { owner: ProcessGeneration, window_id }`; no display fallback when a window share loses its window. | Video encoder must ingest only the exact authorized window/display surface; window-only shares never widen to a display stream on move, straddle, resize, or close. |
| **Capture exclusion & overlay honesty (#132 / #41)** | Sky CUA cursor, glow, and covering windows stay outside the window stream; `OverlayObservationState::proves_scanout_absence()` stays `false` without an explicit #41 `ScanoutOverlayProbe`. | Encoded video frames never include excluded surfaces and never claim scanout overlay absence. |
| **Revocation & immediate purge** | `session.revoked.cancel()` / `encode_fence` aborts in-flight encodes before publish, stops `SCStream`, clears `Regions` tile hashes (`0 B`), and purges cached thumbnails. | Revocation, pause, lock, or Space switch must immediately invalidate the `VTCompressionSession`, flush/discard in-flight NALUs without transmission, and force the decoder to blank its surface. |
| **Per-session isolation** | One `Regions` tracker and one reader per share; `ShareId` isolation (`revoking one share leaves other authorized shares operational`); process-wide stream admission limit (`2` streams). | Dedicated encoder/decoder instances and transport credentials per session/share; never multiplex or share reference frames across sessions or windows. |
| **Generation invalidation** | Monotonic `GenerationChangeEvent` across display/mode/scale/rotation/Space/frame/attachment/PID/lock/consent transitions; stale `encode_fence` drops output. | Every encoded frame / packet header carries `(share_id, generation, consent_generation, sequence, presented_ns)`; generation mismatch drops packets and requires a clean post-fence IDR after explicit revalidation. |
| **No stale decoded frame authorizes input** | `ViewKind::PreviewStreamUpdate` and `SecondaryLocatorThumbnail` carry read-only `PreviewAuthority` and are deterministically refused by `PreviewRouter::validate_dispatch` (`PreviewNotDispatchable`, `StaleGeneration`, `ObservationExpired`); dispatch requires a fresh full-resolution observation + live `TargetHitTester`. | A decoded video frame is strictly **read-only observation**. It can never mint an action token, refresh an `AppShot`, or authorize pointer/keyboard/AX dispatch. |
| **Local takeover beats remote control** | Dedicated HID takeover monitor (`Escape` closes, any other local input pauses) runs on its own thread with a non-blocking state lock (`docs/features/operator-session.md`). | A remote stop/pause message on a video or data channel is advisory only and can never replace, delay, or disarm the local HID takeover guard. |
| **No storage of actual display content** | `RegionPreview` writes `0` bytes to disk; tests and benchmarks use synthetic buffers only. | No recording, ring-buffer dump, or debug bitstream file of real display content may be persisted to disk or uploaded off-device without separate explicit opt-in and review. |

---

## 5. Concrete reopening triggers

Reopen issue #182 (and proceed to step 2's warmed `VTCompressionSession` prototype) **only if all prerequisite conditions in a trigger group are met**:

1. **Consumer capability trigger (mandatory prerequisite):**
   - At least one primary Sky CUA model consumer (OpenAI `gpt-6.1-terra` or its approved Sky CUA successor, Anthropic Claude, or a documented local/remote planner actively used by Sky CUA) ships a **documented, production API** that natively ingests a continuous compressed video stream (`H.264`, `HEVC`, or a codec supported in hardware on Apple Silicon) over a real-time transport **without** forcing client-side or gateway-side re-sampling down to `<= 2 FPS` discrete still images, **and** supports server-side stale-frame dropping / latest-frame semantics.
2. **End-to-end latency or bandwidth trigger (at least one must hold against the #175 baseline):**
   - **High-churn visual workload:** A real Sky CUA workflow requires continuous `>= 10 FPS` full-frame visual updates (e.g., sustained full-viewport scrolling, canvas/video editing, or animation tracking where `> 60%` of pixels change every frame) where the best still-image baseline (`Regions` `WebP q85` effort 0 or `JPEG q85`) exceeds **`50 ms` p95 encode+decode age** or **`3.0 MB/s` sustained payload** (`> 250 KB/frame` at `>= 12 FPS`) AND a video transport demonstrates at least **`>= 2×` lower end-to-end usable-frame p95 age** or **`>= 3×` lower sustained bytes** at equal small-text/target accuracy (0 missed targets, worst-tile error within parity).
   - **Human/remote live-viewer requirement:** A separate reviewed proposal explicitly authorizes streaming live macOS windows to a remote UI viewer over WAN (`< 5 Mbps` uplink) at `>= 15 FPS`, where still-image scroll payloads (`233 KB/frame` WebP = `28 Mbps` at `15 FPS`) saturate the link.
3. **System bottleneck trigger:**
   - Local AX ownership validation (`22–45 ms` p50), AppKit settle (`~549 ms`), and model inference latency have been reduced enough that still-image transform+encode+decode accounts for **`>= 25%` of total observe-to-verified-action latency** on the target workflow.

Until trigger (1) and at least one of (2) or (3) hold, investing in `VTCompressionSession` and WebRTC/data-channel transport adds engineering, memory, chroma-fidelity, and security surface area for **zero end-to-end gain**.

---

## 6. Reproduction

Run the #182 synthetic baseline (all six workloads + reset + JPEG control, release profile, no display content):

```bash
cargo nextest run --release -p sky-cua-capture --run-ignored only --no-capture video_transport_baseline
```

Run the #175 granular cost & break-even sweep:

```bash
cargo nextest run --release -p sky-cua-capture --run-ignored only --no-capture region_costs
```

Query available VideoToolbox hardware encoders on macOS:

```bash
swift -e '
import VideoToolbox
var list: CFArray?
VTCopyVideoEncoderList(nil, &list)
for item in (list as? [[String: Any]] ?? []) {
    print(item[kVTVideoEncoderList_CodecName as String] ?? "",
          "hw=\(item[kVTVideoEncoderList_IsHardwareAccelerated as String] ?? false)",
          item[kVTVideoEncoderList_EncoderID as String] ?? "")
}
'
```

For live macOS Sky Box guest verification of the #175 baseline, see [`2026-12-macos-changed-regions.md`](2026-12-macos-changed-regions.md#reproduction) (`just verify-macos-smokes preview-regions`).
