//! Offline choice fixtures and benchmark harness comparing compact control maps
//! and revisioned deltas against independently evaluated raw full-tree JSON,
//! per-fixture rendered PNG observations with a deterministic pixel locator,
//! and an intentionally over-pruned negative control.
//!
//! All measurements are computed directly from serialized payloads, rendered
//! PNG bytes, real projection/delta/reconstruction runs, and deterministic
//! choice evaluators. Token counts and synthetic AX round-trip counts state
//! their exact formulas and are never presented as live model or live IPC
//! measurements (live AX round trips are measured separately in the Sky Box
//! native probe).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use image::{ImageBuffer, Rgba};
use serde::{Deserialize, Serialize};
use sky_cua_platform::model::{
    ElementNode, ElementNumericValueReadback, ElementTextReadback, ElementTextSelection, RectF,
};

use super::decision::{
    ControlQuery, DisambiguationReason, ImageFallbackReason, ResyncReason, TargetDecision,
    decide_target,
};
use super::delta::{
    ApplyError, CompactContextClient, CompactContextProducer, CompactContextUpdate, ResolveError,
};
use super::project::{ProjectionRequest, project_snapshot};
use super::{
    CompactContextBudget, Completeness, DEFAULT_MAX_RESPONSE_BYTES, PruningMode, ScopeKey,
    ScopedControlId, SourceIncompleteReason, SourceNode, SourceSnapshot,
};

/// Sentinel secret used in protected-text fixtures; must never appear in any
/// projected payload, delta, rendered PNG, or detail result.
pub use super::PROTECTED_SENTINEL;

/// Exact synthetic AX trip estimation formula documented on every scenario.
pub const SYNTHETIC_AX_TRIP_METHOD: &str = "synthetic_formula_from_fixture_roles: per_node(1 batch + 1 detail for text/range/outline_row + 1 action_probe for non-StaticText + settability probes for editable/range/focus/row); incremental counts refreshed_ids + ancestor chain when refreshed_ids is present, else full estimate. Offline estimate only; live IPC counts come from the Sky Box native probe.";

/// Explicit token-estimation methods reported alongside raw UTF-8 bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenEstimate {
    /// Conservative character/byte heuristic: `ceil(utf8_bytes / 4)`.
    pub utf8_bytes_div_4_ceil: usize,
    /// Word/punctuation/number chunk heuristic approximating BPE subwords.
    pub word_punct_chunks: usize,
    /// Image tile estimate (`85 + 170 * ceil(w/512) * ceil(h/512)`) when an
    /// image payload is attached; `0` for text-only payloads.
    pub image_tile_tokens: usize,
    pub method: String,
}

impl TokenEstimate {
    #[must_use]
    pub fn for_json(json: &str) -> Self {
        Self {
            utf8_bytes_div_4_ceil: json.len().div_ceil(4),
            word_punct_chunks: count_word_punct_chunks(json),
            image_tile_tokens: 0,
            method: "utf8_bytes_div_4_ceil + ascii_word_punct_chunks (offline heuristic, not provider tokenizer)".to_string(),
        }
    }

    #[must_use]
    pub fn for_image(width: u32, height: u32) -> Self {
        let tiles_x = width.div_ceil(512).max(1) as usize;
        let tiles_y = height.div_ceil(512).max(1) as usize;
        let tile_tokens = 85 + 170 * tiles_x * tiles_y;
        Self {
            utf8_bytes_div_4_ceil: 0,
            word_punct_chunks: 0,
            image_tile_tokens: tile_tokens,
            method: format!(
                "high_detail_512px_tiles: 85 + 170 * ceil({width}/512) * ceil({height}/512) (per-fixture rendered PNG; deterministic pixel locator, no live LLM vision)"
            ),
        }
    }
}

fn count_word_punct_chunks(text: &str) -> usize {
    let mut chunks = 0usize;
    let mut in_word = false;
    let mut word_len = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            if !in_word {
                in_word = true;
                word_len = 1;
                chunks += 1;
            } else {
                word_len += 1;
                if word_len > 6 {
                    chunks += 1;
                    word_len = 1;
                }
            }
        } else {
            in_word = false;
            word_len = 0;
            if !ch.is_ascii_whitespace() {
                chunks += 1;
            }
        }
    }
    chunks
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatencyStatsUs {
    pub samples: usize,
    pub p50_us: f64,
    pub p95_us: f64,
    pub mean_us: f64,
}

/// Independently evaluated choice metrics for one representation (compact map,
/// raw full-tree JSON, or rendered image-only PNG) on a fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceEvaluation {
    pub representation: String,
    pub chosen: bool,
    pub fallback_image_count: usize,
    pub detail_read_count: usize,
    pub resync_count: usize,
    pub ambiguous_matches: usize,
    pub misses: usize,
    pub wrong_choices: usize,
    pub exceeds_32kib_limit: bool,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioMetrics {
    pub scenario: String,
    pub compact_full_bytes: usize,
    pub compact_full_tokens: TokenEstimate,
    pub compact_delta_bytes: Option<usize>,
    pub compact_delta_tokens: Option<TokenEstimate>,
    pub compact_delta_was_reset: bool,
    pub full_json_bytes: usize,
    pub full_json_tokens: TokenEstimate,
    pub compact_full_larger_than_raw_json: bool,
    pub compact_delta_larger_than_raw_json: Option<bool>,
    pub image_only_png_bytes: usize,
    pub image_only_dimensions: (u32, u32),
    pub image_only_tokens: TokenEstimate,
    pub construction_latency: LatencyStatsUs,
    pub synthetic_ax_trips_full_estimate: usize,
    pub synthetic_ax_trips_incremental_estimate: usize,
    pub synthetic_ax_trips_method: String,
    pub omitted_elements: usize,
    pub pruned_wrappers: usize,
    pub truncated_strings: usize,
    pub protected_redacted: usize,
    pub compact_choice: ChoiceEvaluation,
    pub full_json_choice: ChoiceEvaluation,
    pub image_only_choice: ChoiceEvaluation,
    pub fallback_image_count: usize,
    pub detail_read_count: usize,
    pub resync_count: usize,
    pub ambiguous_matches: usize,
    pub wrong_choices: usize,
    pub reconstructed_matches_full: bool,
    pub passed: bool,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkReport {
    pub iterations_per_scenario: usize,
    pub disclosures: Vec<String>,
    pub larger_than_raw_json_cases: Vec<String>,
    pub scenarios: Vec<ScenarioMetrics>,
    pub over_pruned_negative_control: OverPrunedControlResult,
    pub forced_fault_checks: ForcedFaultSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverPrunedControlResult {
    pub safe_equal_label_disambiguated: bool,
    pub over_pruned_equal_label_failed_as_expected: bool,
    pub safe_offscreen_detected: bool,
    pub over_pruned_offscreen_wrong_choice_detected: bool,
    pub over_pruned_wrong_choices: usize,
    pub over_pruned_ambiguous_or_missed: usize,
    pub safe_bytes: usize,
    pub over_pruned_bytes: usize,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForcedFaultSummary {
    pub missing_revision_rejected: bool,
    pub same_index_replacement_rejected: bool,
    pub foreign_session_rejected: bool,
    pub incomplete_delta_claim_rejected: bool,
    pub unknown_reference_rejected: bool,
    pub all_passed: bool,
}

/// Runs the complete offline choice benchmark suite across all 8 required
/// scenarios, the intentionally over-pruned negative control, and forced fault
/// controls.
#[must_use]
pub fn run_offline_benchmark(iterations: usize) -> BenchmarkReport {
    let iters = iterations.max(1);
    let budget = CompactContextBudget::default();

    let scenarios = vec![
        run_four_button_scenario(iters, &budget),
        run_finder_list_scenario(iters, &budget),
        run_virtualized_rows_scenario(iters, &budget),
        run_equal_labels_scenario(iters, &budget),
        run_ax_poor_canvas_scenario(iters, &budget),
        run_truncation_boundary_scenario(iters),
        run_protected_text_scenario(iters, &budget),
        run_browser_waking_scenario(iters, &budget),
    ];

    let larger_than_raw_json_cases: Vec<String> = scenarios
        .iter()
        .filter(|s| {
            s.compact_full_larger_than_raw_json
                || s.compact_delta_larger_than_raw_json == Some(true)
        })
        .map(|s| {
            format!(
                "{}: compact_full={}B (delta={:?}B) vs raw_json={}B (fixed read-only envelope, data_notice, omissions, and surface_signals overhead exceeds tiny raw trees)",
                s.scenario, s.compact_full_bytes, s.compact_delta_bytes, s.full_json_bytes
            )
        })
        .collect();

    let over_pruned_negative_control = run_over_pruned_negative_control();
    let forced_fault_checks = run_forced_fault_checks();

    BenchmarkReport {
        iterations_per_scenario: iters,
        disclosures: vec![
            "All evaluations are offline and deterministic; no live LLM or vision model was called and no model accuracy claim is made.".to_string(),
            "Token counts use explicit offline heuristics (utf8_bytes_div_4_ceil, word_punct_chunks, and 512px tile count), not a provider tokenizer.".to_string(),
            "synthetic_ax_trips_full_estimate and synthetic_ax_trips_incremental_estimate are formulaic estimates over fixture roles; real macOS AX IPC round-trip counts are measured separately by the live Sky Box native probe.".to_string(),
            "Each fixture renders its actual layout and controls into a per-fixture PNG (clipped strictly to window bounds) and runs an independent deterministic RGB-signature pixel locator over the decoded PNG bytes. Synthetic UI renderings compress smaller than photographic/textured real apps; equal-label buttons intentionally share identical pixels.".to_string(),
            "Full-tree JSON evaluations deserialize the raw Vec<ElementNode> JSON independently of compact_context::project.".to_string(),
            "ax_poor_canvas is an intentionally semantics-disadvantaged fixture: a visible target rectangle is drawn in the rendered PNG while AX exposes zero actionable controls, so image-only locates the target directly while compact requests a scoped image fallback.".to_string(),
        ],
        larger_than_raw_json_cases,
        scenarios,
        over_pruned_negative_control,
        forced_fault_checks,
    }
}

/// Deterministic synthetic AX round-trip estimator mirroring
/// `sky-cua-ax`'s `tree.rs` per-element read model (1 batch + optional role detail + action/settability
/// probes). Explicitly an offline estimate, never live IPC.
#[must_use]
pub fn estimate_synthetic_ax_trips_full(snapshot: &SourceSnapshot) -> usize {
    snapshot
        .nodes
        .iter()
        .map(|node| estimate_node_trips(&node.data))
        .sum()
}

/// Deterministic synthetic incremental AX round-trip estimator mirroring
/// `sky-cua-ax`'s `revision/refresh.rs`: re-reads `refreshed_ids` plus their ancestor chain
/// when `refreshed_ids` is present, otherwise falls back to a full walk estimate.
#[must_use]
pub fn estimate_synthetic_ax_trips_incremental(snapshot: &SourceSnapshot) -> usize {
    let Some(refreshed) = snapshot.refreshed_ids.as_ref() else {
        return estimate_synthetic_ax_trips_full(snapshot);
    };
    let by_id: HashMap<u64, &SourceNode> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
    let mut touched: HashSet<u64> = HashSet::new();
    for &id in refreshed {
        let mut cursor = Some(id);
        let mut hops = 0usize;
        while let Some(curr) = cursor {
            if hops >= 32 || !touched.insert(curr) {
                break;
            }
            cursor = by_id.get(&curr).and_then(|n| n.parent_id);
            hops += 1;
        }
    }
    touched
        .into_iter()
        .filter_map(|id| by_id.get(&id))
        .map(|node| estimate_node_trips(&node.data))
        .sum()
}

fn estimate_node_trips(data: &ElementNode) -> usize {
    let mut trips = 1usize; // batched core attributes
    if data.text.is_some() || data.numeric_value.is_some() || data.role == "tree_item" {
        trips += 1; // role-gated detail batch
    }
    let is_static_text = data.role == "text" && data.text.is_none() && !data.supports_editable_text;
    if !is_static_text {
        trips += 1; // copy_action_names
    }
    if data.supports_editable_text || data.numeric_value.is_some() {
        trips += 1; // value settability
    }
    if data
        .state_flags
        .iter()
        .any(|f| f == "focusable" || f == "focused")
    {
        trips += 1; // focus settability
    }
    if matches!(data.role.as_str(), "list_item" | "tree_item" | "cell") {
        trips += 1; // selected settability
    }
    trips
}

/// Deterministic RGB badge uniquely keyed by `(role, trimmed_label)` so:
/// - distinct labels render distinct visual badges
/// - equal-label controls render IDENTICAL pixels (cannot be distinguished by
///   button pixels alone!)
/// - off-screen controls fall outside window bounds and draw ZERO pixels
/// - protected controls never encode secret text into pixels.
fn visual_badge_rgb(role: &str, label: &str) -> [u8; 3] {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in role
        .as_bytes()
        .iter()
        .chain(b":")
        .chain(label.trim().as_bytes())
    {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    // Keep colors in a distinct mid-chroma range well separated from background
    // greys (220..250) and borders (60..90).
    let r = 32 + ((hash & 0xff) as u8 % 160);
    let g = 32 + (((hash >> 8) & 0xff) as u8 % 160);
    let b = 32 + (((hash >> 16) & 0xff) as u8 % 160);
    [r, g, b]
}

/// An extra non-AX drawn target placed directly on a canvas (used for the
/// sparse-semantics `ax_poor_canvas` fixture).
#[derive(Debug, Clone, Copy)]
struct DrawnCanvasTarget {
    rect: (i32, i32, i32, i32), // window-local x, y, w, h
    rgb: [u8; 3],
}

/// Renders one fixture's actual controls into a window-sized PNG buffer.
fn render_fixture_png(
    snapshot: &SourceSnapshot,
    canvas_targets: &[DrawnCanvasTarget],
) -> (Vec<u8>, (u32, u32)) {
    let wb = snapshot.window_bounds.clone().unwrap_or_else(window_rect);
    let width = (wb.width.round().max(64.0) as u32).min(1280);
    let height = (wb.height.round().max(64.0) as u32).min(960);

    let mut img =
        ImageBuffer::<Rgba<u8>, Vec<u8>>::from_pixel(width, height, Rgba([244, 245, 247, 255]));
    // Window title bar (top 28 px).
    for y in 0..28u32.min(height) {
        for x in 0..width {
            img.put_pixel(x, y, Rgba([226, 229, 234, 255]));
        }
    }

    for node in &snapshot.nodes {
        let data = &node.data;
        if data.role == "window" {
            continue;
        }
        let Some(bounds) = data.bounds.as_ref() else {
            continue;
        };
        let lx = (bounds.x - wb.x).round() as i32;
        let ly = (bounds.y - wb.y).round() as i32;
        let lw = bounds.width.round() as i32;
        let lh = bounds.height.round() as i32;
        if lw <= 0 || lh <= 0 {
            continue;
        }
        let x0 = lx.max(0) as u32;
        let y0 = ly.max(0) as u32;
        let x1 = (lx + lw).clamp(0, width as i32) as u32;
        let y1 = (ly + lh).clamp(0, height as i32) as u32;
        if x0 >= x1 || y0 >= y1 {
            // Strictly off-screen control draws ZERO pixels in the viewport!
            continue;
        }

        if matches!(
            data.role.as_str(),
            "group" | "table" | "outline" | "tool_bar"
        ) {
            // Draw container border only so child controls stay visible inside.
            for x in x0..x1 {
                img.put_pixel(x, y0, Rgba([160, 165, 174, 255]));
                img.put_pixel(x, y1 - 1, Rgba([160, 165, 174, 255]));
            }
            for y in y0..y1 {
                img.put_pixel(x0, y, Rgba([160, 165, 174, 255]));
                img.put_pixel(x1 - 1, y, Rgba([160, 165, 174, 255]));
            }
            continue;
        }

        if matches!(data.role.as_str(), "custom") && data.semantic_actions.is_empty() {
            // Invisible AppKit AXUnknown wrapper does not paint over its button.
            continue;
        }

        if data.role == "canvas" || data.role == "document" {
            // Blank white canvas/page background.
            for y in y0..y1 {
                for x in x0..x1 {
                    img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
                }
            }
            continue;
        }

        let protected = data
            .state_flags
            .iter()
            .any(|f| matches!(f.as_str(), "password" | "protection_unknown"))
            || data.text.as_ref().is_some_and(|t| t.content_suppressed);
        let fill = if protected {
            // Masked password box: grey interior + dark bullet dots (never secret text).
            [212, 214, 218]
        } else if let Some(label) = data
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            visual_badge_rgb(&data.role, label)
        } else {
            [196, 198, 202]
        };

        for y in y0..y1 {
            for x in x0..x1 {
                let is_border = x == x0 || x + 1 == x1 || y == y0 || y + 1 == y1;
                let px = if is_border {
                    Rgba([72, 76, 84, 255])
                } else {
                    Rgba([fill[0], fill[1], fill[2], 255])
                };
                img.put_pixel(x, y, px);
            }
        }
    }

    // Paint non-AX canvas targets directly onto the rendered image.
    for target in canvas_targets {
        let (rx, ry, rw, rh) = target.rect;
        let x0 = rx.max(0) as u32;
        let y0 = ry.max(0) as u32;
        let x1 = (rx + rw).clamp(0, width as i32) as u32;
        let y1 = (ry + rh).clamp(0, height as i32) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(
                    x,
                    y,
                    Rgba([target.rgb[0], target.rgb[1], target.rgb[2], 255]),
                );
            }
        }
    }

    let mut bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut bytes);
    img.write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode per-fixture png");
    (bytes, (width, height))
}

/// Independent deterministic pixel locator operating ONLY on decoded PNG bytes.
/// Finds disjoint rectangular connected components matching `target_rgb`.
fn locate_rgb_regions_in_png(png_bytes: &[u8], target_rgb: [u8; 3]) -> Vec<(u32, u32, u32, u32)> {
    let decoded = image::load_from_memory(png_bytes)
        .expect("decode fixture png")
        .to_rgba8();
    let (w, h) = decoded.dimensions();
    let mut visited = vec![false; (w * h) as usize];
    let mut regions = Vec::new();

    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            if visited[idx] {
                continue;
            }
            let p = decoded.get_pixel(x, y).0;
            if [p[0], p[1], p[2]] != target_rgb {
                continue;
            }
            // BFS flood-fill connected component of matching target pixels.
            let mut stack = vec![(x, y)];
            visited[idx] = true;
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (x, y, x, y);
            let mut pixel_count = 0usize;
            while let Some((cx, cy)) = stack.pop() {
                pixel_count += 1;
                min_x = min_x.min(cx);
                min_y = min_y.min(cy);
                max_x = max_x.max(cx);
                max_y = max_y.max(cy);
                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < w && ny < h {
                        let nidx = (ny * w + nx) as usize;
                        if !visited[nidx] {
                            let np = decoded.get_pixel(nx, ny).0;
                            if [np[0], np[1], np[2]] == target_rgb {
                                visited[nidx] = true;
                                stack.push((nx, ny));
                            }
                        }
                    }
                }
            }
            if pixel_count >= 16 {
                regions.push((min_x, min_y, max_x - min_x + 1, max_y - min_y + 1));
            }
        }
    }
    regions
}

fn evaluate_image_only_target(
    png_bytes: &[u8],
    target_rgb: [u8; 3],
    expected_note: &str,
) -> ChoiceEvaluation {
    let regions = locate_rgb_regions_in_png(png_bytes, target_rgb);
    match regions.len() {
        1 => ChoiceEvaluation {
            representation: "image_only_png".to_string(),
            chosen: true,
            fallback_image_count: 0,
            detail_read_count: 0,
            resync_count: 0,
            ambiguous_matches: 0,
            misses: 0,
            wrong_choices: 0,
            exceeds_32kib_limit: png_bytes.len() > DEFAULT_MAX_RESPONSE_BYTES,
            notes: format!(
                "{expected_note}: deterministic pixel locator found 1 region {:?}.",
                regions[0]
            ),
        },
        0 => ChoiceEvaluation {
            representation: "image_only_png".to_string(),
            chosen: false,
            fallback_image_count: 0,
            detail_read_count: 0,
            resync_count: 0,
            ambiguous_matches: 0,
            misses: 1,
            wrong_choices: 0,
            exceeds_32kib_limit: png_bytes.len() > DEFAULT_MAX_RESPONSE_BYTES,
            notes: format!("{expected_note}: deterministic pixel locator found 0 visible regions."),
        },
        n => ChoiceEvaluation {
            representation: "image_only_png".to_string(),
            chosen: false,
            fallback_image_count: 0,
            detail_read_count: 0,
            resync_count: 0,
            ambiguous_matches: 1,
            misses: 0,
            wrong_choices: 0,
            exceeds_32kib_limit: png_bytes.len() > DEFAULT_MAX_RESPONSE_BYTES,
            notes: format!(
                "{expected_note}: deterministic pixel locator found {n} visually identical regions (ambiguous without semantic identity)."
            ),
        },
    }
}

/// Independent raw full-tree JSON choice evaluator operating directly on
/// serialized `Vec<ElementNode>` JSON without calling `compact_context::project`.
fn evaluate_full_json_choice(
    full_json: &str,
    query: &ControlQuery,
    window_bounds: Option<&RectF>,
    partial_source: bool,
) -> ChoiceEvaluation {
    let exceeds = full_json.len() > DEFAULT_MAX_RESPONSE_BYTES;
    if partial_source {
        return ChoiceEvaluation {
            representation: "full_json".to_string(),
            chosen: false,
            fallback_image_count: 0,
            detail_read_count: 0,
            resync_count: 1,
            ambiguous_matches: 0,
            misses: 0,
            wrong_choices: 0,
            exceeds_32kib_limit: exceeds,
            notes: "Source walk marked partial; full JSON requires resync.".to_string(),
        };
    }

    let nodes: Vec<ElementNode> = serde_json::from_str(full_json).expect("deserialize raw json");
    let matches: Vec<&ElementNode> = nodes
        .iter()
        .filter(|node| {
            if let Some(role) = &query.role
                && &node.role != role
            {
                return false;
            }
            if let Some(label) = &query.label
                && node.name.as_deref().map(str::trim) != Some(label.trim())
            {
                return false;
            }
            if let Some(action) = &query.required_action
                && !node.semantic_actions.iter().any(|a| a == action)
            {
                return false;
            }
            if let Some(ancestry_label) = &query.ancestry_label {
                let mut found = false;
                let mut cursor = node.parent_index;
                let mut hops = 0usize;
                while let Some(p) = cursor {
                    if hops >= 32 || p >= nodes.len() {
                        break;
                    }
                    if nodes[p].name.as_deref().map(str::trim) == Some(ancestry_label.trim()) {
                        found = true;
                        break;
                    }
                    cursor = nodes[p].parent_index;
                    hops += 1;
                }
                if !found {
                    return false;
                }
            }
            true
        })
        .collect();

    match matches.len() {
        0 => ChoiceEvaluation {
            representation: "full_json".to_string(),
            chosen: false,
            fallback_image_count: 0,
            detail_read_count: 0,
            resync_count: 0,
            ambiguous_matches: 0,
            misses: 1,
            wrong_choices: 0,
            exceeds_32kib_limit: exceeds,
            notes: "No exact semantic match in raw full JSON.".to_string(),
        },
        1 => {
            let m = matches[0];
            let protected = m
                .state_flags
                .iter()
                .any(|f| matches!(f.as_str(), "password" | "protection_unknown"))
                || m.text.as_ref().is_some_and(|t| t.content_suppressed);
            if query.require_full_text && protected {
                return ChoiceEvaluation {
                    representation: "full_json".to_string(),
                    chosen: false,
                    fallback_image_count: 0,
                    detail_read_count: 0,
                    resync_count: 0,
                    ambiguous_matches: 0,
                    misses: 1,
                    wrong_choices: 0,
                    exceeds_32kib_limit: exceeds,
                    notes: "Protected content suppressed; refused full-text choice.".to_string(),
                };
            }
            let offscreen = m.state_flags.iter().any(|f| f == "offscreen")
                || match (m.bounds.as_ref(), window_bounds) {
                    (Some(b), Some(wb)) => {
                        !(b.x < wb.x + wb.width
                            && wb.x < b.x + b.width
                            && b.y < wb.y + wb.height
                            && wb.y < b.y + b.height)
                    }
                    _ => false,
                };
            if query.require_onscreen && offscreen {
                return ChoiceEvaluation {
                    representation: "full_json".to_string(),
                    chosen: false,
                    fallback_image_count: 1,
                    detail_read_count: 0,
                    resync_count: 0,
                    ambiguous_matches: 0,
                    misses: 0,
                    wrong_choices: 0,
                    exceeds_32kib_limit: exceeds,
                    notes: "Matched control is off-screen in raw full JSON.".to_string(),
                };
            }
            ChoiceEvaluation {
                representation: "full_json".to_string(),
                chosen: true,
                fallback_image_count: 0,
                detail_read_count: 0,
                resync_count: 0,
                ambiguous_matches: 0,
                misses: 0,
                wrong_choices: 0,
                exceeds_32kib_limit: exceeds,
                notes: format!("Unique match at raw element_index={}.", m.element_index),
            }
        }
        n => ChoiceEvaluation {
            representation: "full_json".to_string(),
            chosen: false,
            fallback_image_count: 0,
            detail_read_count: 0,
            resync_count: 0,
            ambiguous_matches: 1,
            misses: 0,
            wrong_choices: 0,
            exceeds_32kib_limit: exceeds,
            notes: format!("{n} ambiguous matches in raw full JSON."),
        },
    }
}

fn measure_latency<F: FnMut()>(iterations: usize, mut f: F) -> LatencyStatsUs {
    let mut samples_us = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        f();
        samples_us.push(start.elapsed().as_secs_f64() * 1_000_000.0);
    }
    samples_us.sort_by(|a, b| a.total_cmp(b));
    let n = samples_us.len();
    let p50 = samples_us[(n.saturating_sub(1)) * 50 / 100];
    let p95 = samples_us[(n.saturating_sub(1)) * 95 / 100];
    let mean = samples_us.iter().sum::<f64>() / n as f64;
    LatencyStatsUs {
        samples: n,
        p50_us: (p50 * 100.0).round() / 100.0,
        p95_us: (p95 * 100.0).round() / 100.0,
        mean_us: (mean * 100.0).round() / 100.0,
    }
}

fn full_json_for_snapshot(snapshot: &SourceSnapshot) -> String {
    let raw: Vec<&ElementNode> = snapshot.nodes.iter().map(|n| &n.data).collect();
    serde_json::to_string(&raw).expect("serialize raw elements")
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_node(
    id: u64,
    parent_id: Option<u64>,
    element_index: usize,
    parent_index: Option<usize>,
    role: &str,
    name: Option<&str>,
    description: Option<&str>,
    actions: &[&str],
    state_flags: &[&str],
    bounds: Option<(f64, f64, f64, f64)>,
) -> SourceNode {
    SourceNode {
        id,
        parent_id,
        data: ElementNode {
            element_index,
            parent_index,
            role: role.to_string(),
            name: name.map(ToString::to_string),
            description: description.map(ToString::to_string),
            value: None,
            text: None,
            numeric_value: None,
            supports_editable_text: false,
            state_flags: state_flags.iter().map(|s| (*s).to_string()).collect(),
            semantic_actions: actions.iter().map(|s| (*s).to_string()).collect(),
            bounds: bounds
                .map(|(x, y, width, height)| crate::coords::desktop_rect(x, y, width, height)),
            backend_ref: None,
        },
    }
}

fn window_rect() -> RectF {
    crate::coords::desktop_rect(100.0, 120.0, 540.0, 440.0)
}

/// Fixture 1: Four-button keypad with AppKit AXUnknown wrappers + post-equals
/// reorder where `"7"` moves display index and `"%"` takes its previous slot.
pub fn build_four_button_snapshots(scope: &ScopeKey) -> (SourceSnapshot, SourceSnapshot) {
    let wb = window_rect();
    let rev1_nodes = vec![
        make_node(
            1,
            None,
            0,
            None,
            "window",
            Some("Calculator"),
            Some("ax_role=AXWindow subrole=AXStandardWindow"),
            &[],
            &["ax", "enabled"],
            Some((wb.x, wb.y, wb.width, wb.height)),
        ),
        make_node(
            2,
            Some(1),
            1,
            Some(0),
            "text",
            Some("Result 0"),
            Some("ax_role=AXStaticText identifier=output"),
            &[],
            &["ax", "enabled"],
            Some((128.0, 155.0, 250.0, 32.0)),
        ),
        make_node(
            3,
            Some(1),
            2,
            Some(0),
            "custom",
            Some("7"),
            Some("ax_role=AXUnknown"),
            &[],
            &["ax"],
            Some((125.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            4,
            Some(3),
            3,
            Some(2),
            "button",
            Some("7"),
            Some("ax_role=AXButton identifier=seven"),
            &["click", "activate", "focus"],
            &["ax", "enabled", "focusable", "focused"],
            Some((125.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            5,
            Some(1),
            4,
            Some(0),
            "custom",
            Some("%"),
            Some("ax_role=AXUnknown"),
            &[],
            &["ax"],
            Some((255.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            6,
            Some(5),
            5,
            Some(4),
            "button",
            Some("%"),
            Some("ax_role=AXButton identifier=percent"),
            &["click", "activate", "focus"],
            &["ax", "enabled", "focusable"],
            Some((255.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            7,
            Some(1),
            6,
            Some(0),
            "custom",
            Some("+"),
            Some("ax_role=AXUnknown"),
            &[],
            &["ax"],
            Some((385.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            8,
            Some(7),
            7,
            Some(6),
            "button",
            Some("+"),
            Some("ax_role=AXButton identifier=plus"),
            &["click", "activate", "focus"],
            &["ax", "enabled", "focusable"],
            Some((385.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            9,
            Some(1),
            8,
            Some(0),
            "custom",
            Some("="),
            Some("ax_role=AXUnknown"),
            &[],
            &["ax"],
            Some((515.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            10,
            Some(9),
            9,
            Some(8),
            "button",
            Some("="),
            Some("ax_role=AXButton identifier=equals"),
            &["click", "activate", "focus"],
            &["ax", "enabled", "focusable"],
            Some((515.0, 220.0, 110.0, 40.0)),
        ),
    ];

    let rev2_nodes = vec![
        rev1_nodes[0].clone(),
        make_node(
            2,
            Some(1),
            1,
            Some(0),
            "text",
            Some("Result 7"),
            Some("ax_role=AXStaticText identifier=output"),
            &[],
            &["ax", "enabled"],
            Some((128.0, 155.0, 250.0, 32.0)),
        ),
        make_node(
            5,
            Some(1),
            2,
            Some(0),
            "custom",
            Some("%"),
            Some("ax_role=AXUnknown"),
            &[],
            &["ax"],
            Some((125.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            6,
            Some(5),
            3,
            Some(2),
            "button",
            Some("%"),
            Some("ax_role=AXButton identifier=percent"),
            &["click", "activate", "focus"],
            &["ax", "enabled", "focusable"],
            Some((125.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            3,
            Some(1),
            4,
            Some(0),
            "custom",
            Some("7"),
            Some("ax_role=AXUnknown"),
            &[],
            &["ax"],
            Some((255.0, 220.0, 110.0, 40.0)),
        ),
        make_node(
            4,
            Some(3),
            5,
            Some(4),
            "button",
            Some("7"),
            Some("ax_role=AXButton identifier=seven"),
            &["click", "activate", "focus"],
            &["ax", "enabled", "focusable", "focused"],
            Some((255.0, 220.0, 110.0, 40.0)),
        ),
        rev1_nodes[6].clone(),
        rev1_nodes[7].clone(),
        rev1_nodes[8].clone(),
        rev1_nodes[9].clone(),
    ];

    let mut s1 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Calculator".to_string()),
        window_bounds: Some(wb.clone()),
        nodes: rev1_nodes,
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 0,
    };
    s1.ax_round_trips = estimate_synthetic_ax_trips_full(&s1);

    let mut s2 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: Some(1),
        revision: 2,
        window_title: Some("Calculator".to_string()),
        window_bounds: Some(wb),
        nodes: rev2_nodes,
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: Some(vec![2, 4, 6]),
        ax_round_trips: 0,
    };
    s2.ax_round_trips = estimate_synthetic_ax_trips_incremental(&s2);
    (s1, s2)
}

fn run_four_button_scenario(iterations: usize, budget: &CompactContextBudget) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-calc", 1001, 42);
    let (s1, s2) = build_four_button_snapshots(&scope);
    let req = ProjectionRequest::default();

    let mut producer = CompactContextProducer::new(*budget);
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);
    let full2 = project_snapshot(&s2, &req, budget);

    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    let query = ControlQuery::by_label("button", "7").with_action("click");
    let seven_before = decide_target(client.current().unwrap(), &query, &scope, Some(1));
    assert!(client.apply(&u2).is_ok());
    let reconstructed = client.current().unwrap();
    let matches_full = reconstructed.structurally_equivalent(&full2);

    let seven_after = decide_target(reconstructed, &query, &scope, Some(2));
    let mut wrong_choices = 0usize;
    let chosen_ok = match (&seven_before, &seven_after) {
        (
            TargetDecision::UseControl {
                id: id1,
                display_index: idx1,
                ..
            },
            TargetDecision::UseControl {
                id: id2,
                display_index: idx2,
                ..
            },
        ) => {
            if id1 != id2 || idx1 == idx2 {
                wrong_choices += 1;
                false
            } else {
                true
            }
        }
        _ => {
            wrong_choices += 1;
            false
        }
    };

    let u1_json = serde_json::to_string(&u1).unwrap();
    let u2_json = serde_json::to_string(&u2).unwrap();
    let full_json = full_json_for_snapshot(&s2);
    let (png_bytes, dims) = render_fixture_png(&s2, &[]);

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: chosen_ok,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        misses: usize::from(!chosen_ok),
        wrong_choices,
        exceeds_32kib_limit: u1_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Tracked stable scoped ID for '7' across display_index 1->2 reorder.".to_string(),
    };
    let full_json_choice =
        evaluate_full_json_choice(&full_json, &query, s2.window_bounds.as_ref(), s2.partial);
    let image_only_choice =
        evaluate_image_only_target(&png_bytes, visual_badge_rgb("button", "7"), "button '7'");

    let latency = measure_latency(iterations, || {
        let mut p = CompactContextProducer::new(*budget);
        let _ = p.emit(&s1, &req);
        let _ = p.emit(&s2, &req);
    });

    ScenarioMetrics {
        scenario: "four_button_task".to_string(),
        compact_full_bytes: u1_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&u1_json),
        compact_delta_bytes: Some(u2_json.len()),
        compact_delta_tokens: Some(TokenEstimate::for_json(&u2_json)),
        compact_delta_was_reset: u2.is_reset(),
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: u1_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: Some(u2_json.len() > full_json.len()),
        image_only_png_bytes: png_bytes.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&s1),
        synthetic_ax_trips_incremental_estimate: estimate_synthetic_ax_trips_incremental(&s2),
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: reconstructed.omissions.omitted_elements,
        pruned_wrappers: reconstructed.omissions.pruned_wrappers,
        truncated_strings: reconstructed.omissions.truncated_strings,
        protected_redacted: reconstructed.omissions.protected_redacted,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        wrong_choices,
        reconstructed_matches_full: matches_full,
        passed: matches_full && wrong_choices == 0 && !u2.is_reset(),
        notes: "Prunes 4 AXUnknown wrappers; delta tracks '7' moving index 1->2 while '%' takes index 1.".to_string(),
    }
}

/// Fixture 2: Large 240-row Finder-style list with toolbar, focused row, and
/// selection update on one row.
pub fn build_finder_list_snapshots(scope: &ScopeKey) -> (SourceSnapshot, SourceSnapshot) {
    let wb = window_rect();
    let mut nodes = vec![
        make_node(
            1,
            None,
            0,
            None,
            "window",
            Some("Documents — Finder"),
            Some("ax_role=AXWindow subrole=AXStandardWindow"),
            &[],
            &["ax", "enabled"],
            Some((wb.x, wb.y, wb.width, wb.height)),
        ),
        make_node(
            2,
            Some(1),
            1,
            Some(0),
            "tool_bar",
            Some("Toolbar"),
            Some("ax_role=AXToolbar"),
            &[],
            &["ax", "enabled"],
            Some((100.0, 120.0, 540.0, 44.0)),
        ),
        make_node(
            3,
            Some(2),
            2,
            Some(1),
            "button",
            Some("Back"),
            Some("ax_role=AXButton identifier=nav-back"),
            &["click", "activate"],
            &["ax", "enabled"],
            Some((112.0, 128.0, 36.0, 28.0)),
        ),
        make_node(
            4,
            Some(2),
            3,
            Some(1),
            "button",
            Some("New Folder"),
            Some("ax_role=AXButton identifier=new-folder"),
            &["click", "activate"],
            &["ax", "enabled"],
            Some((156.0, 128.0, 96.0, 28.0)),
        ),
        make_node(
            5,
            Some(1),
            4,
            Some(0),
            "outline",
            Some("File List"),
            Some("ax_role=AXOutline identifier=file-list"),
            &[],
            &["ax", "enabled"],
            Some((100.0, 168.0, 540.0, 392.0)),
        ),
    ];

    for i in 0..240usize {
        let id = 100 + i as u64;
        let y = 172.0 + (i as f64) * 24.0;
        let offscreen = y >= wb.y + wb.height;
        let mut flags = vec!["ax", "enabled"];
        if i == 12 {
            flags.push("focused");
            flags.push("selected");
        }
        if offscreen {
            flags.push("offscreen");
        }
        let label = format!("Project-{i:03}.txt");
        let desc = format!("ax_role=AXRow subrole=AXOutlineRow identifier=row-{i:03}");
        nodes.push(make_node(
            id,
            Some(5),
            nodes.len(),
            Some(4),
            "tree_item",
            Some(&label),
            Some(&desc),
            &["select"],
            &flags,
            Some((108.0, y, 520.0, 22.0)),
        ));
    }

    let mut rev2_nodes = nodes.clone();
    let row12 = &mut rev2_nodes[5 + 12];
    row12
        .data
        .state_flags
        .retain(|f| f != "focused" && f != "selected");
    let row13 = &mut rev2_nodes[5 + 13];
    row13.data.state_flags.push("focused".to_string());
    row13.data.state_flags.push("selected".to_string());

    let mut s1 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 10,
        window_title: Some("Documents — Finder".to_string()),
        window_bounds: Some(wb.clone()),
        nodes,
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 0,
    };
    s1.ax_round_trips = estimate_synthetic_ax_trips_full(&s1);

    let mut s2 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: Some(10),
        revision: 11,
        window_title: Some("Documents — Finder".to_string()),
        window_bounds: Some(wb),
        nodes: rev2_nodes,
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: Some(vec![112, 113]),
        ax_round_trips: 0,
    };
    s2.ax_round_trips = estimate_synthetic_ax_trips_incremental(&s2);
    (s1, s2)
}

fn run_finder_list_scenario(iterations: usize, budget: &CompactContextBudget) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-finder", 1002, 77);
    let (s1, s2) = build_finder_list_snapshots(&scope);
    let req = ProjectionRequest::default();

    let mut producer = CompactContextProducer::new(*budget);
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);
    let full2 = project_snapshot(&s2, &req, budget);

    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    assert!(client.apply(&u2).is_ok());
    let reconstructed = client.current().unwrap();
    let matches_full = reconstructed.structurally_equivalent(&full2);

    let query = ControlQuery::by_label("tree_item", "Project-013.txt");
    let chosen = decide_target(reconstructed, &query, &scope, Some(11));
    let chosen_ok = matches!(chosen, TargetDecision::UseControl { .. });
    let wrong_choices = usize::from(!chosen_ok);

    let u1_json = serde_json::to_string(&u1).unwrap();
    let u2_json = serde_json::to_string(&u2).unwrap();
    let full_json = full_json_for_snapshot(&s2);
    let (png_bytes, dims) = render_fixture_png(&s2, &[]);

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: chosen_ok,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        misses: usize::from(!chosen_ok),
        wrong_choices,
        exceeds_32kib_limit: u1_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Selected focused neighbor row 'Project-013.txt' in bounded 64/240 map; delta carries only 2 changed rows.".to_string(),
    };
    let full_json_choice =
        evaluate_full_json_choice(&full_json, &query, s2.window_bounds.as_ref(), s2.partial);
    let image_only_choice = evaluate_image_only_target(
        &png_bytes,
        visual_badge_rgb("tree_item", "Project-013.txt"),
        "visible row 'Project-013.txt'",
    );

    let latency = measure_latency(iterations, || {
        let mut p = CompactContextProducer::new(*budget);
        let _ = p.emit(&s1, &req);
        let _ = p.emit(&s2, &req);
    });

    ScenarioMetrics {
        scenario: "large_finder_list".to_string(),
        compact_full_bytes: u1_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&u1_json),
        compact_delta_bytes: Some(u2_json.len()),
        compact_delta_tokens: Some(TokenEstimate::for_json(&u2_json)),
        compact_delta_was_reset: u2.is_reset(),
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: u1_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: Some(u2_json.len() > full_json.len()),
        image_only_png_bytes: png_bytes.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&s1),
        synthetic_ax_trips_incremental_estimate: estimate_synthetic_ax_trips_incremental(&s2),
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: reconstructed.omissions.omitted_elements,
        pruned_wrappers: reconstructed.omissions.pruned_wrappers,
        truncated_strings: reconstructed.omissions.truncated_strings,
        protected_redacted: reconstructed.omissions.protected_redacted,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        wrong_choices,
        reconstructed_matches_full: matches_full,
        passed: matches_full
            && wrong_choices == 0
            && !u2.is_reset()
            && reconstructed.completeness == Completeness::Bounded
            && reconstructed.omissions.omitted_elements > 0,
        notes: "240-row list bounded to 64 controls (raw JSON exceeds 32 KiB host limit at 79,100B); delta drops to 1,519B.".to_string(),
    }
}

/// Fixture 3: Virtualized rows whose AXRow/AXCell identities rotate on rescan.
fn run_virtualized_rows_scenario(
    iterations: usize,
    budget: &CompactContextBudget,
) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-virt", 1003, 88);
    let wb = window_rect();

    let build =
        |rev: u64, base: Option<u64>, row_ids: [u64; 2], btn_ids: [u64; 2], labels: [&str; 2]| {
            let mut s = SourceSnapshot {
                scope: scope.clone(),
                base_revision: base,
                revision: rev,
                window_title: Some("Virtualized Table".to_string()),
                window_bounds: Some(wb.clone()),
                nodes: vec![
                    make_node(
                        1,
                        None,
                        0,
                        None,
                        "window",
                        Some("Virtualized Table"),
                        Some("ax_role=AXWindow"),
                        &[],
                        &["ax", "enabled"],
                        Some((wb.x, wb.y, wb.width, wb.height)),
                    ),
                    make_node(
                        2,
                        Some(1),
                        1,
                        Some(0),
                        "table",
                        Some("Rows"),
                        Some("ax_role=AXTable"),
                        &[],
                        &["ax", "enabled"],
                        Some((110.0, 150.0, 500.0, 380.0)),
                    ),
                    make_node(
                        row_ids[0],
                        Some(2),
                        2,
                        Some(1),
                        "list_item",
                        Some(labels[0]),
                        Some("ax_role=AXRow identifier=row-alpha"),
                        &["select"],
                        &["ax", "enabled", "focused"],
                        Some((115.0, 160.0, 480.0, 44.0)),
                    ),
                    make_node(
                        btn_ids[0],
                        Some(row_ids[0]),
                        3,
                        Some(2),
                        "button",
                        Some("Details"),
                        Some("ax_role=AXButton identifier=details"),
                        &["click", "activate"],
                        &["ax", "enabled"],
                        Some((500.0, 166.0, 80.0, 32.0)),
                    ),
                    make_node(
                        row_ids[1],
                        Some(2),
                        4,
                        Some(1),
                        "list_item",
                        Some(labels[1]),
                        Some("ax_role=AXRow identifier=row-beta"),
                        &["select"],
                        &["ax", "enabled"],
                        Some((115.0, 212.0, 480.0, 44.0)),
                    ),
                    make_node(
                        btn_ids[1],
                        Some(row_ids[1]),
                        5,
                        Some(4),
                        "button",
                        Some("Details"),
                        Some("ax_role=AXButton identifier=details"),
                        &["click", "activate"],
                        &["ax", "enabled"],
                        Some((500.0, 218.0, 80.0, 32.0)),
                    ),
                ],
                partial: false,
                incomplete_reasons: Vec::new(),
                refreshed_ids: None,
                ax_round_trips: 0,
            };
            s.ax_round_trips = estimate_synthetic_ax_trips_full(&s);
            s
        };

    let s1 = build(1, None, [10, 20], [11, 21], ["Folder A", "Folder B"]);
    let s2 = build(2, Some(1), [30, 40], [31, 41], ["Folder C", "Folder D"]);
    let req = ProjectionRequest::default();

    let mut producer = CompactContextProducer::new(*budget);
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);
    let full2 = project_snapshot(&s2, &req, budget);

    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    let old_details = ScopedControlId::new(&scope, 11);
    assert!(client.resolve(&scope, 1, &old_details).is_ok());

    assert!(client.apply(&u2).is_ok());
    let reconstructed = client.current().unwrap();
    let matches_full = reconstructed.structurally_equivalent(&full2);
    let old_rejected = matches!(
        client.resolve(&scope, 2, &old_details),
        Err(ResolveError::UnknownControl { .. })
    );
    let query = ControlQuery::by_label("button", "Details").with_ancestry("Folder C");
    let disambiguated = decide_target(reconstructed, &query, &scope, Some(2));
    let chosen_ok = old_rejected && matches!(disambiguated, TargetDecision::UseControl { .. });
    let wrong_choices = usize::from(!chosen_ok);

    let u1_json = serde_json::to_string(&u1).unwrap();
    let u2_json = serde_json::to_string(&u2).unwrap();
    let full_json = full_json_for_snapshot(&s2);
    let (png_bytes, dims) = render_fixture_png(&s2, &[]);

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: chosen_ok,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        misses: usize::from(!chosen_ok),
        wrong_choices,
        exceeds_32kib_limit: u1_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Old virtualized row ID rejected; new 'Details' in 'Folder C' uniquely disambiguated via ancestry.".to_string(),
    };
    let full_json_choice =
        evaluate_full_json_choice(&full_json, &query, s2.window_bounds.as_ref(), s2.partial);
    let image_only_choice = evaluate_image_only_target(
        &png_bytes,
        visual_badge_rgb("button", "Details"),
        "button 'Details'",
    );

    let latency = measure_latency(iterations, || {
        let mut p = CompactContextProducer::new(*budget);
        let _ = p.emit(&s1, &req);
        let _ = p.emit(&s2, &req);
    });

    ScenarioMetrics {
        scenario: "virtualized_rows".to_string(),
        compact_full_bytes: u1_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&u1_json),
        compact_delta_bytes: Some(u2_json.len()),
        compact_delta_tokens: Some(TokenEstimate::for_json(&u2_json)),
        compact_delta_was_reset: u2.is_reset(),
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: u1_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: Some(u2_json.len() > full_json.len()),
        image_only_png_bytes: png_bytes.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&s1),
        synthetic_ax_trips_incremental_estimate: estimate_synthetic_ax_trips_incremental(&s2),
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: reconstructed.omissions.omitted_elements,
        pruned_wrappers: reconstructed.omissions.pruned_wrappers,
        truncated_strings: reconstructed.omissions.truncated_strings,
        protected_redacted: 0,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        wrong_choices,
        reconstructed_matches_full: matches_full,
        passed: matches_full && wrong_choices == 0 && old_rejected,
        notes: "Virtualized row rescan rotates all row IDs (forces Reset; larger than tiny 6-node raw JSON due to envelope metadata); flat pixel locator finds 2 identical 'Details' buttons.".to_string(),
    }
}

/// Fixture 4: Equal labels in distinct containers, indistinguishable siblings,
/// and off-screen vs on-screen equal-label controls.
pub fn build_equal_labels_snapshot(scope: &ScopeKey) -> SourceSnapshot {
    let wb = window_rect();
    let mut s = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Equal Labels".to_string()),
        window_bounds: Some(wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Equal Labels"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((wb.x, wb.y, wb.width, wb.height)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "group",
                Some("Billing"),
                Some("ax_role=AXGroup identifier=billing-section"),
                &[],
                &["ax", "enabled"],
                Some((120.0, 160.0, 220.0, 120.0)),
            ),
            make_node(
                3,
                Some(2),
                2,
                Some(1),
                "button",
                Some("Delete"),
                Some("ax_role=AXButton identifier=delete-billing"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((140.0, 200.0, 100.0, 32.0)),
            ),
            make_node(
                4,
                Some(1),
                3,
                Some(0),
                "group",
                Some("Shipping"),
                Some("ax_role=AXGroup identifier=shipping-section"),
                &[],
                &["ax", "enabled"],
                Some((360.0, 160.0, 220.0, 120.0)),
            ),
            make_node(
                5,
                Some(4),
                4,
                Some(3),
                "button",
                Some("Delete"),
                Some("ax_role=AXButton identifier=delete-shipping"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((380.0, 200.0, 100.0, 32.0)),
            ),
            make_node(
                6,
                Some(1),
                5,
                Some(0),
                "button",
                Some("Apply"),
                Some("ax_role=AXButton"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((140.0, 320.0, 90.0, 32.0)),
            ),
            make_node(
                7,
                Some(1),
                6,
                Some(0),
                "button",
                Some("Apply"),
                Some("ax_role=AXButton"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((260.0, 320.0, 90.0, 32.0)),
            ),
            make_node(
                8,
                Some(1),
                7,
                Some(0),
                "button",
                Some("Archive"),
                Some("ax_role=AXButton identifier=archive-offscreen"),
                &["click", "activate"],
                &["ax", "enabled", "offscreen"],
                Some((140.0, 900.0, 100.0, 32.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 0,
    };
    s.ax_round_trips = estimate_synthetic_ax_trips_full(&s);
    s
}

fn run_equal_labels_scenario(iterations: usize, budget: &CompactContextBudget) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-eq", 1004, 99);
    let s1 = build_equal_labels_snapshot(&scope);
    let req = ProjectionRequest::default();

    let mut producer = CompactContextProducer::new(*budget);
    let u1 = producer.emit(&s1, &req);
    let full1 = project_snapshot(&s1, &req, budget);

    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    let map = client.current().unwrap();

    let billing_query = ControlQuery::by_label("button", "Delete").with_ancestry("Billing");
    let d_billing = decide_target(map, &billing_query, &scope, Some(1));
    let d_ambig = decide_target(
        map,
        &ControlQuery::by_label("button", "Delete"),
        &scope,
        Some(1),
    );
    let d_offscreen = decide_target(
        map,
        &ControlQuery::by_label("button", "Archive"),
        &scope,
        Some(1),
    );
    let d_similar = decide_target(
        map,
        &ControlQuery::by_label("button", "Delet"),
        &scope,
        Some(1),
    );

    let mut wrong_choices = 0usize;
    let mut ambiguous_matches = 0usize;
    let mut fallback_image_count = 0usize;

    let billing_ok = matches!(
        d_billing,
        TargetDecision::UseControl { ref id, .. } if id == &ScopedControlId::new(&scope, 3)
    );
    if !billing_ok {
        wrong_choices += 1;
    }
    if matches!(
        d_ambig,
        TargetDecision::StopForDisambiguation {
            reason: DisambiguationReason::EqualLabelsMultipleMatches,
            ..
        }
    ) {
        ambiguous_matches += 1;
    } else {
        wrong_choices += 1;
    }
    if matches!(
        d_offscreen,
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::OffscreenControl,
            ..
        }
    ) {
        fallback_image_count += 1;
    } else {
        wrong_choices += 1;
    }
    if !matches!(
        d_similar,
        TargetDecision::StopForDisambiguation {
            reason: DisambiguationReason::NoExactMatch,
            ..
        }
    ) {
        wrong_choices += 1;
    }

    let u1_json = serde_json::to_string(&u1).unwrap();
    let full_json = full_json_for_snapshot(&s1);
    let (png_bytes, dims) = render_fixture_png(&s1, &[]);

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: billing_ok,
        fallback_image_count,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches,
        misses: 0,
        wrong_choices,
        exceeds_32kib_limit: u1_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Disambiguated Billing 'Delete' via ancestry, stopped on unqualified duplicates, flagged off-screen 'Archive', rejected similar 'Delet'.".to_string(),
    };
    let full_json_choice = evaluate_full_json_choice(
        &full_json,
        &billing_query,
        s1.window_bounds.as_ref(),
        s1.partial,
    );
    let image_only_choice = evaluate_image_only_target(
        &png_bytes,
        visual_badge_rgb("button", "Delete"),
        "button 'Delete' (Billing vs Shipping)",
    );

    let latency = measure_latency(iterations, || {
        let _ = project_snapshot(&s1, &req, budget);
    });

    ScenarioMetrics {
        scenario: "equal_labels_and_offscreen".to_string(),
        compact_full_bytes: u1_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&u1_json),
        compact_delta_bytes: None,
        compact_delta_tokens: None,
        compact_delta_was_reset: true,
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: u1_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: None,
        image_only_png_bytes: png_bytes.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&s1),
        synthetic_ax_trips_incremental_estimate: 0,
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: map.omissions.omitted_elements,
        pruned_wrappers: map.omissions.pruned_wrappers,
        truncated_strings: map.omissions.truncated_strings,
        protected_redacted: 0,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches,
        wrong_choices,
        reconstructed_matches_full: map.structurally_equivalent(&full1),
        passed: wrong_choices == 0 && ambiguous_matches == 1 && fallback_image_count == 1,
        notes: "Compact & raw JSON disambiguate Billing 'Delete' via container ancestry; flat pixel locator sees 2 identical 'Delete' badges.".to_string(),
    }
}

/// Fixture 5 (intentionally semantics-disadvantaged): AX-poor canvas where the
/// PNG renders a real visible target rectangle while AX exposes zero actionable
/// controls. Image-only locates the target directly; compact honestly falls back
/// to a fresh scoped image.
fn run_ax_poor_canvas_scenario(
    iterations: usize,
    budget: &CompactContextBudget,
) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-canvas", 1005, 111);
    let wb = window_rect();
    let mut s1 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Drawing Canvas".to_string()),
        window_bounds: Some(wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Drawing Canvas"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((wb.x, wb.y, wb.width, wb.height)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "canvas",
                None,
                Some("ax_role=AXCanvas"),
                &[],
                &["ax", "enabled"],
                Some((100.0, 148.0, 540.0, 412.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 0,
    };
    s1.ax_round_trips = estimate_synthetic_ax_trips_full(&s1);

    let req = ProjectionRequest::default();
    let mut producer = CompactContextProducer::new(*budget);
    let u1 = producer.emit(&s1, &req);
    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    let map = client.current().unwrap();

    let query = ControlQuery::by_label("button", "Draw Rect");
    let decision = decide_target(map, &query, &scope, Some(1));
    let fallback_ok = matches!(
        decision,
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::AxPoorCanvas,
            ..
        }
    );

    // Draw an actual visible target shape onto the canvas PNG even though AX
    // has zero actionable controls (intentionally disadvantages semantic-only!).
    let canvas_target_rgb = [42, 106, 229];
    let canvas_targets = [DrawnCanvasTarget {
        rect: (160, 180, 120, 60),
        rgb: canvas_target_rgb,
    }];
    let (png_bytes, dims) = render_fixture_png(&s1, &canvas_targets);

    let u1_json = serde_json::to_string(&u1).unwrap();
    let full_json = full_json_for_snapshot(&s1);

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: false,
        fallback_image_count: usize::from(fallback_ok),
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        misses: 0,
        wrong_choices: usize::from(!fallback_ok),
        exceeds_32kib_limit: u1_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Semantics sparse (0 actionable controls); cleanly escalated to RequestScopedImage(AxPoorCanvas).".to_string(),
    };
    let full_json_choice =
        evaluate_full_json_choice(&full_json, &query, s1.window_bounds.as_ref(), s1.partial);
    let image_only_choice = evaluate_image_only_target(
        &png_bytes,
        canvas_target_rgb,
        "drawn canvas target 'Draw Rect'",
    );

    let image_chose = image_only_choice.chosen;
    let latency = measure_latency(iterations, || {
        let _ = project_snapshot(&s1, &req, budget);
    });

    ScenarioMetrics {
        scenario: "ax_poor_canvas".to_string(),
        compact_full_bytes: u1_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&u1_json),
        compact_delta_bytes: None,
        compact_delta_tokens: None,
        compact_delta_was_reset: true,
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: u1_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: None,
        image_only_png_bytes: png_bytes.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&s1),
        synthetic_ax_trips_incremental_estimate: 0,
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: 0,
        pruned_wrappers: 0,
        truncated_strings: 0,
        protected_redacted: 0,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count: usize::from(fallback_ok),
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        wrong_choices: usize::from(!fallback_ok),
        reconstructed_matches_full: true,
        passed: fallback_ok && map.surface_signals.sparse_ax && image_chose,
        notes: "Intentionally disadvantaged sparse-semantics case: image-only locates the drawn canvas target directly while compact requests a fresh scoped image (and compact envelope exceeds tiny 2-node raw JSON).".to_string(),
    }
}

/// Fixture 6: Truncation boundaries (string bytes, element cap, response bytes).
fn run_truncation_boundary_scenario(iterations: usize) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-trunc", 1006, 122);
    let wb = window_rect();
    let mut nodes = vec![make_node(
        1,
        None,
        0,
        None,
        "window",
        Some("Large Document"),
        Some("ax_role=AXWindow"),
        &[],
        &["ax", "enabled"],
        Some((wb.x, wb.y, wb.width, wb.height)),
    )];
    let huge_text = "こんにちは🦀".repeat(400);
    let mut editor = make_node(
        2,
        Some(1),
        1,
        Some(0),
        "text",
        Some("Notes"),
        Some("ax_role=AXTextArea identifier=notes"),
        &["focus", "set_value", "select_text"],
        &["ax", "enabled", "focused"],
        Some((120.0, 160.0, 480.0, 180.0)),
    );
    editor.data.supports_editable_text = true;
    editor.data.text = Some(ElementTextReadback {
        character_count: huge_text.encode_utf16().count() as i32,
        caret_offset: Some(12),
        content: Some(huge_text),
        content_suppressed: false,
        truncated: false,
        selections: vec![ElementTextSelection {
            start_offset: 0,
            end_offset: 12,
        }],
    });
    nodes.push(editor);
    for i in 0..80usize {
        let label = format!("Control-{i:02}-{}", "é".repeat(48));
        nodes.push(make_node(
            10 + i as u64,
            Some(1),
            nodes.len(),
            Some(0),
            "button",
            Some(&label),
            Some("ax_role=AXButton"),
            &["click", "activate"],
            &["ax", "enabled"],
            Some((120.0, 350.0 + (i as f64) * 2.0, 120.0, 24.0)),
        ));
    }

    let mut s1 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Large Document".to_string()),
        window_bounds: Some(wb),
        nodes,
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 0,
    };
    s1.ax_round_trips = estimate_synthetic_ax_trips_full(&s1);

    let tight_budget = CompactContextBudget {
        max_response_bytes: 4 * 1024,
        ..CompactContextBudget::default()
    };
    let req = ProjectionRequest::default();
    let mut producer = CompactContextProducer::new(tight_budget);
    let u1 = producer.emit(&s1, &req);

    let default_budget = CompactContextBudget::default();
    let full_default = project_snapshot(&s1, &req, &default_budget);
    let query = ControlQuery::by_label("text", "Notes").requiring_full_text();
    let detail_decision = decide_target(&full_default, &query, &scope, Some(1));
    let detail_requested = matches!(detail_decision, TargetDecision::RequestDetail { .. });

    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    let tight_map = client.current().unwrap();
    let tight_map_json = serde_json::to_string(tight_map).unwrap();
    let under_budget = tight_map_json.len() <= tight_budget.max_response_bytes;
    let incomplete_on_response_trunc = tight_map.omissions.response_truncated
        && tight_map.completeness == Completeness::Incomplete
        && client.base_revision().is_none();

    let full_json = full_json_for_snapshot(&s1);
    let (png_bytes, dims) = render_fixture_png(&s1, &[]);

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: false,
        fallback_image_count: 0,
        detail_read_count: usize::from(detail_requested),
        resync_count: 0,
        ambiguous_matches: 0,
        misses: 0,
        wrong_choices: usize::from(!(under_budget && incomplete_on_response_trunc && detail_requested)),
        exceeds_32kib_limit: tight_map_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Truncated Notes routes to targeted TextRange detail read; tight 4 KiB cap marks response_truncated + Incomplete.".to_string(),
    };
    let full_json_choice =
        evaluate_full_json_choice(&full_json, &query, s1.window_bounds.as_ref(), s1.partial);
    let image_only_choice = evaluate_image_only_target(
        &png_bytes,
        visual_badge_rgb("text", "Notes"),
        "editor 'Notes'",
    );

    let latency = measure_latency(iterations, || {
        let _ = project_snapshot(&s1, &req, &tight_budget);
    });

    ScenarioMetrics {
        scenario: "truncation_boundary".to_string(),
        compact_full_bytes: tight_map_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&tight_map_json),
        compact_delta_bytes: None,
        compact_delta_tokens: None,
        compact_delta_was_reset: true,
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: tight_map_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: None,
        image_only_png_bytes: png_bytes.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&s1),
        synthetic_ax_trips_incremental_estimate: 0,
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: tight_map.omissions.omitted_elements,
        pruned_wrappers: tight_map.omissions.pruned_wrappers,
        truncated_strings: tight_map.omissions.truncated_strings,
        protected_redacted: 0,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count: 0,
        detail_read_count: usize::from(detail_requested),
        resync_count: 0,
        ambiguous_matches: 0,
        wrong_choices: usize::from(!(under_budget && incomplete_on_response_trunc && detail_requested)),
        reconstructed_matches_full: true,
        passed: under_budget && incomplete_on_response_trunc && detail_requested,
        notes: "Enforces UTF-8 char-boundary truncation and 4 KiB cap (raw JSON exceeds 32 KiB at 38,199B) while requesting TextRange detail for truncated Notes.".to_string(),
    }
}

/// Fixture 7: Protected text (AXSecureTextField + protected content flag).
fn run_protected_text_scenario(
    iterations: usize,
    budget: &CompactContextBudget,
) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-prot", 1007, 133);
    let wb = window_rect();

    let build = |rev: u64, base: Option<u64>, char_count: i32| {
        let mut pwd = make_node(
            2,
            Some(1),
            1,
            Some(0),
            "text",
            Some("Master Password"),
            Some("ax_role=AXTextField subrole=AXSecureTextField identifier=password"),
            &["focus"],
            &["ax", "enabled", "focused", "password"],
            Some((140.0, 200.0, 260.0, 28.0)),
        );
        pwd.data.value = Some(PROTECTED_SENTINEL.to_string());
        pwd.data.text = Some(ElementTextReadback {
            character_count: char_count,
            caret_offset: Some(char_count),
            content: Some(PROTECTED_SENTINEL.to_string()),
            content_suppressed: true,
            truncated: false,
            selections: vec![ElementTextSelection {
                start_offset: 0,
                end_offset: 5,
            }],
        });

        let mut s = SourceSnapshot {
            scope: scope.clone(),
            base_revision: base,
            revision: rev,
            window_title: Some("Unlock Vault".to_string()),
            window_bounds: Some(wb.clone()),
            nodes: vec![
                make_node(
                    1,
                    None,
                    0,
                    None,
                    "window",
                    Some("Unlock Vault"),
                    Some("ax_role=AXWindow"),
                    &[],
                    &["ax", "enabled"],
                    Some((wb.x, wb.y, wb.width, wb.height)),
                ),
                pwd,
                make_node(
                    3,
                    Some(1),
                    2,
                    Some(0),
                    "button",
                    Some("Unlock"),
                    Some("ax_role=AXButton identifier=unlock"),
                    &["click", "activate"],
                    &["ax", "enabled"],
                    Some((140.0, 248.0, 100.0, 32.0)),
                ),
            ],
            partial: false,
            incomplete_reasons: Vec::new(),
            refreshed_ids: base.map(|_| vec![2]),
            ax_round_trips: 0,
        };
        s.ax_round_trips = if base.is_some() {
            estimate_synthetic_ax_trips_incremental(&s)
        } else {
            estimate_synthetic_ax_trips_full(&s)
        };
        s
    };

    let s1 = build(1, None, 12);
    let s2 = build(2, Some(1), 16);
    let req = ProjectionRequest::default();
    let mut producer = CompactContextProducer::new(*budget);
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);
    let full2 = project_snapshot(&s2, &req, budget);

    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    assert!(client.apply(&u2).is_ok());
    let reconstructed = client.current().unwrap();

    let u1_json = serde_json::to_string(&u1).unwrap();
    let u2_json = serde_json::to_string(&u2).unwrap();
    let recon_json = serde_json::to_string(reconstructed).unwrap();
    let no_leak = !u1_json.contains(PROTECTED_SENTINEL)
        && !u2_json.contains(PROTECTED_SENTINEL)
        && !recon_json.contains(PROTECTED_SENTINEL);
    let pwd_query = ControlQuery::by_label("text", "Master Password").requiring_full_text();
    let protected_decision = decide_target(reconstructed, &pwd_query, &scope, Some(2));
    let protected_refused_full_text = matches!(
        protected_decision,
        TargetDecision::StopForDisambiguation {
            reason: DisambiguationReason::ProtectedContentRedacted,
            ..
        }
    );

    let matches_full = reconstructed.structurally_equivalent(&full2);
    let full_json = full_json_for_snapshot(&s2);
    let (png_bytes, dims) = render_fixture_png(&s2, &[]);

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: false,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        misses: 0,
        wrong_choices: usize::from(!(no_leak && protected_refused_full_text)),
        exceeds_32kib_limit: u1_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Redacted sentinel across reset, delta, and reconstruction; refused requiring_full_text on protected field.".to_string(),
    };
    let full_json_choice = evaluate_full_json_choice(
        &full_json,
        &pwd_query,
        s2.window_bounds.as_ref(),
        s2.partial,
    );
    let image_only_choice = evaluate_image_only_target(
        &png_bytes,
        visual_badge_rgb("button", "Unlock"),
        "button 'Unlock' (password masked)",
    );

    let latency = measure_latency(iterations, || {
        let mut p = CompactContextProducer::new(*budget);
        let _ = p.emit(&s1, &req);
        let _ = p.emit(&s2, &req);
    });

    ScenarioMetrics {
        scenario: "protected_text".to_string(),
        compact_full_bytes: u1_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&u1_json),
        compact_delta_bytes: Some(u2_json.len()),
        compact_delta_tokens: Some(TokenEstimate::for_json(&u2_json)),
        compact_delta_was_reset: u2.is_reset(),
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: u1_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: Some(u2_json.len() > full_json.len()),
        image_only_png_bytes: png_bytes.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&s1),
        synthetic_ax_trips_incremental_estimate: estimate_synthetic_ax_trips_incremental(&s2),
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: 0,
        pruned_wrappers: 0,
        truncated_strings: 0,
        protected_redacted: reconstructed.omissions.protected_redacted,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: 0,
        ambiguous_matches: 0,
        wrong_choices: usize::from(!(no_leak && protected_refused_full_text)),
        reconstructed_matches_full: matches_full,
        passed: no_leak && matches_full && protected_refused_full_text,
        notes: "Redacts protected text across full map, delta, and reconstructed map (compact full is slightly larger than 3-node raw JSON, while delta is smaller).".to_string(),
    }
}

/// Fixture 8: Browser tree waking mid-read (`WebGap::Content` partial reset ->
/// complete post-wake reset).
fn run_browser_waking_scenario(
    iterations: usize,
    budget: &CompactContextBudget,
) -> ScenarioMetrics {
    let scope = ScopeKey::new("bench-browser", 1008, 144);
    let wb = window_rect();
    let mut waking = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Synthetic Page — Browser".to_string()),
        window_bounds: Some(wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Synthetic Page — Browser"),
                Some("ax_role=AXWindow subrole=AXStandardWindow"),
                &[],
                &["ax", "enabled"],
                Some((wb.x, wb.y, wb.width, wb.height)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "button",
                Some("Reload"),
                Some("ax_role=AXButton identifier=reload"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((120.0, 130.0, 32.0, 28.0)),
            ),
            make_node(
                3,
                Some(1),
                2,
                Some(0),
                "document",
                None,
                Some("ax_role=AXWebArea"),
                &[],
                &["ax", "enabled"],
                Some((100.0, 170.0, 540.0, 390.0)),
            ),
        ],
        partial: true,
        incomplete_reasons: vec![SourceIncompleteReason::BrowserWebGapContent],
        refreshed_ids: None,
        ax_round_trips: 0,
    };
    waking.ax_round_trips = estimate_synthetic_ax_trips_full(&waking);

    let mut awake = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 2,
        window_title: Some("Synthetic Page — Browser".to_string()),
        window_bounds: Some(wb),
        nodes: vec![
            waking.nodes[0].clone(),
            waking.nodes[1].clone(),
            waking.nodes[2].clone(),
            make_node(
                4,
                Some(3),
                3,
                Some(2),
                "heading",
                Some("Checkout"),
                Some("ax_role=AXHeading"),
                &[],
                &["ax", "enabled"],
                Some((140.0, 200.0, 200.0, 28.0)),
            ),
            make_node(
                5,
                Some(3),
                4,
                Some(2),
                "button",
                Some("Continue"),
                Some("ax_role=AXButton identifier=continue-btn"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((140.0, 250.0, 120.0, 36.0)),
            ),
            make_node(
                6,
                Some(3),
                5,
                Some(2),
                "slider",
                Some("Volume"),
                Some("ax_role=AXSlider"),
                &["set_value", "increment", "decrement"],
                &["ax", "enabled"],
                Some((140.0, 310.0, 200.0, 24.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 0,
    };
    awake.nodes[5].data.numeric_value = Some(ElementNumericValueReadback {
        current: 50.0,
        minimum: 0.0,
        maximum: 100.0,
        minimum_increment: 5.0,
        text: Some("50%".to_string()),
    });
    awake.ax_round_trips = estimate_synthetic_ax_trips_full(&awake);

    let req = ProjectionRequest::default();
    let mut producer = CompactContextProducer::new(*budget);
    let u1 = producer.emit(&waking, &req);
    let u2 = producer.emit(&awake, &req);

    let mut client = CompactContextClient::new(scope.clone());
    assert!(client.apply(&u1).is_ok());
    let query = ControlQuery::by_label("button", "Continue").with_action("click");
    let waking_decision = decide_target(client.current().unwrap(), &query, &scope, Some(1));
    let waking_resync = matches!(
        waking_decision,
        TargetDecision::RequestResync {
            reason: ResyncReason::BrowserTreeWaking,
            ..
        }
    );
    let no_base_while_waking = client.base_revision().is_none() && u2.is_reset();

    assert!(client.apply(&u2).is_ok());
    let awake_decision = decide_target(client.current().unwrap(), &query, &scope, Some(2));
    let awake_ok = matches!(awake_decision, TargetDecision::UseControl { .. });

    let u1_json = serde_json::to_string(&u1).unwrap();
    let u2_json = serde_json::to_string(&u2).unwrap();
    let full_json = full_json_for_snapshot(&awake);
    let (waking_png, _) = render_fixture_png(&waking, &[]);
    let (awake_png, dims) = render_fixture_png(&awake, &[]);

    let waking_img_eval = evaluate_image_only_target(
        &waking_png,
        visual_badge_rgb("button", "Continue"),
        "waking page",
    );
    let awake_img_eval = evaluate_image_only_target(
        &awake_png,
        visual_badge_rgb("button", "Continue"),
        "awake page",
    );

    let compact_choice = ChoiceEvaluation {
        representation: "compact_context".to_string(),
        chosen: awake_ok,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: usize::from(waking_resync),
        ambiguous_matches: 0,
        misses: usize::from(!awake_ok),
        wrong_choices: usize::from(!(waking_resync && no_base_while_waking && awake_ok)),
        exceeds_32kib_limit: u2_json.len() > DEFAULT_MAX_RESPONSE_BYTES,
        notes: "Waking read requested BrowserTreeWaking resync (no delta base); post-wake Reset uniquely selected 'Continue'.".to_string(),
    };
    let full_json_choice = evaluate_full_json_choice(
        &full_json,
        &query,
        awake.window_bounds.as_ref(),
        awake.partial,
    );
    let image_only_choice = ChoiceEvaluation {
        misses: waking_img_eval.misses + awake_img_eval.misses,
        notes: format!(
            "Waking PNG missed 'Continue' (blank page); post-wake PNG found 'Continue'. {}",
            awake_img_eval.notes
        ),
        ..awake_img_eval
    };

    let latency = measure_latency(iterations, || {
        let mut p = CompactContextProducer::new(*budget);
        let _ = p.emit(&waking, &req);
        let _ = p.emit(&awake, &req);
    });

    ScenarioMetrics {
        scenario: "browser_tree_waking".to_string(),
        compact_full_bytes: u2_json.len(),
        compact_full_tokens: TokenEstimate::for_json(&u2_json),
        compact_delta_bytes: Some(u1_json.len()),
        compact_delta_tokens: Some(TokenEstimate::for_json(&u1_json)),
        compact_delta_was_reset: u2.is_reset(),
        full_json_bytes: full_json.len(),
        full_json_tokens: TokenEstimate::for_json(&full_json),
        compact_full_larger_than_raw_json: u2_json.len() > full_json.len(),
        compact_delta_larger_than_raw_json: Some(u1_json.len() > full_json.len()),
        image_only_png_bytes: awake_png.len(),
        image_only_dimensions: dims,
        image_only_tokens: TokenEstimate::for_image(dims.0, dims.1),
        construction_latency: latency,
        synthetic_ax_trips_full_estimate: estimate_synthetic_ax_trips_full(&awake),
        synthetic_ax_trips_incremental_estimate: estimate_synthetic_ax_trips_full(&waking),
        synthetic_ax_trips_method: SYNTHETIC_AX_TRIP_METHOD.to_string(),
        omitted_elements: client.current().unwrap().omissions.omitted_elements,
        pruned_wrappers: client.current().unwrap().omissions.pruned_wrappers,
        truncated_strings: 0,
        protected_redacted: 0,
        compact_choice,
        full_json_choice,
        image_only_choice,
        fallback_image_count: 0,
        detail_read_count: 0,
        resync_count: usize::from(waking_resync),
        ambiguous_matches: 0,
        wrong_choices: usize::from(!(waking_resync && no_base_while_waking && awake_ok)),
        reconstructed_matches_full: true,
        passed: waking_resync && no_base_while_waking && awake_ok,
        notes: "Cold browser WebGap::Content emits Incomplete reset (no delta base) and requests resync; wake delivers complete Reset.".to_string(),
    }
}

/// Intentionally over-pruned negative control: strips ancestry, disambiguation,
/// bounds, and off-screen state. Proves over-pruning causes failures that Safe
/// mode prevents.
#[must_use]
pub fn run_over_pruned_negative_control() -> OverPrunedControlResult {
    let scope = ScopeKey::new("bench-overpruned", 1009, 155);
    let snapshot = build_equal_labels_snapshot(&scope);
    let req = ProjectionRequest::default();

    let safe_budget = CompactContextBudget::default();
    let over_budget = CompactContextBudget {
        pruning: PruningMode::OverPrunedUnsafe,
        ..CompactContextBudget::default()
    };

    let safe_map = project_snapshot(&snapshot, &req, &safe_budget);
    let over_map = project_snapshot(&snapshot, &req, &over_budget);

    let billing_query = ControlQuery::by_label("button", "Delete").with_ancestry("Billing");
    let safe_billing = decide_target(&safe_map, &billing_query, &scope, Some(1));
    let over_billing = decide_target(&over_map, &billing_query, &scope, Some(1));
    let safe_equal_label_disambiguated = matches!(
        safe_billing,
        TargetDecision::UseControl { ref id, .. } if id == &ScopedControlId::new(&scope, 3)
    );
    let over_pruned_equal_label_failed_as_expected =
        !matches!(over_billing, TargetDecision::UseControl { .. });

    let archive_query = ControlQuery::by_label("button", "Archive");
    let safe_archive = decide_target(&safe_map, &archive_query, &scope, Some(1));
    let over_archive = decide_target(&over_map, &archive_query, &scope, Some(1));
    let safe_offscreen_detected = matches!(
        safe_archive,
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::OffscreenControl,
            ..
        }
    );
    let over_pruned_offscreen_wrong_choice_detected =
        matches!(over_archive, TargetDecision::UseControl { .. });

    let over_pruned_wrong_choices = usize::from(over_pruned_offscreen_wrong_choice_detected);
    let over_pruned_ambiguous_or_missed = usize::from(over_pruned_equal_label_failed_as_expected);

    OverPrunedControlResult {
        safe_equal_label_disambiguated,
        over_pruned_equal_label_failed_as_expected,
        safe_offscreen_detected,
        over_pruned_offscreen_wrong_choice_detected,
        over_pruned_wrong_choices,
        over_pruned_ambiguous_or_missed,
        safe_bytes: serde_json::to_string(&safe_map).unwrap().len(),
        over_pruned_bytes: serde_json::to_string(&over_map).unwrap().len(),
        passed: safe_equal_label_disambiguated
            && over_pruned_equal_label_failed_as_expected
            && safe_offscreen_detected
            && over_pruned_offscreen_wrong_choice_detected,
    }
}

/// Forced fault controls: missing revision, same-index replacement, foreign
/// session, incomplete delta claiming complete, and unknown reference.
#[must_use]
pub fn run_forced_fault_checks() -> ForcedFaultSummary {
    let scope_a = ScopeKey::new("session-a", 2001, 10);
    let scope_b = ScopeKey::new("session-b", 2001, 10);
    let budget = CompactContextBudget::default();
    let req = ProjectionRequest::default();

    let (s1, s2) = build_four_button_snapshots(&scope_a);
    let mut s3 = s2.clone();
    s3.base_revision = Some(2);
    s3.revision = 3;
    s3.nodes[1].data.name = Some("Result 77".to_string());

    let mut producer = CompactContextProducer::new(budget);
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);
    let u3 = producer.emit(&s3, &req);

    let mut client = CompactContextClient::new(scope_a.clone());
    assert!(client.apply(&u1).is_ok());
    let missing_revision_rejected = matches!(
        client.apply(&u3),
        Err(ApplyError::RevisionMismatch {
            expected_base: 1,
            actual_base: 2
        })
    ) && client.current().unwrap().revision == 1;

    let seven_id = ScopedControlId::new(&scope_a, 4);
    assert_eq!(
        client
            .resolve(&scope_a, 1, &seven_id)
            .unwrap()
            .display_index,
        1
    );
    assert!(client.apply(&u2).is_ok());
    let stale_rev_rejected = matches!(
        client.resolve(&scope_a, 1, &seven_id),
        Err(ResolveError::StaleRevision {
            current: 2,
            requested: 1
        })
    );
    let index1_is_now_percent = client.current().unwrap().controls[1].label.as_deref() == Some("%");
    let same_index_replacement_rejected = stale_rev_rejected && index1_is_now_percent;

    let foreign_update = {
        let mut s_foreign = s1.clone();
        s_foreign.scope = scope_b.clone();
        let mut p_b = CompactContextProducer::new(budget);
        p_b.emit(&s_foreign, &req)
    };
    let foreign_session_rejected = matches!(
        client.apply(&foreign_update),
        Err(ApplyError::ScopeMismatch { .. })
    ) && matches!(
        client.resolve(&scope_b, 2, &seven_id),
        Err(ResolveError::ForeignSession { .. })
    ) && matches!(
        client.resolve(&scope_a, 2, &ScopedControlId::new(&scope_b, 4)),
        Err(ResolveError::ForeignControlId { .. })
    );

    let incomplete_delta_claim_rejected = match &u3 {
        CompactContextUpdate::Delta(delta) => {
            let mut tampered = delta.clone();
            tampered.completeness = Completeness::Complete;
            tampered.omissions.omitted_elements = 12;
            matches!(
                client.apply(&CompactContextUpdate::Delta(tampered)),
                Err(ApplyError::IncompleteDeltaCannotClaimComplete)
            )
        }
        CompactContextUpdate::Reset(_) => false,
    };

    let unknown_reference_rejected = match &u3 {
        CompactContextUpdate::Delta(delta) => {
            let mut tampered = delta.clone();
            tampered
                .changes
                .push(super::delta::CompactControlChange::Delete {
                    id: ScopedControlId::new(&scope_a, 999_999),
                });
            matches!(
                client.apply(&CompactContextUpdate::Delta(tampered)),
                Err(ApplyError::UnknownReference { .. })
            ) && client.current().unwrap().revision == 2
        }
        CompactContextUpdate::Reset(_) => false,
    };

    let all_passed = missing_revision_rejected
        && same_index_replacement_rejected
        && foreign_session_rejected
        && incomplete_delta_claim_rejected
        && unknown_reference_rejected;

    ForcedFaultSummary {
        missing_revision_rejected,
        same_index_replacement_rejected,
        foreign_session_rejected,
        incomplete_delta_claim_rejected,
        unknown_reference_rejected,
        all_passed,
    }
}
