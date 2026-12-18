//! Bounded focus/target subtree projection with safe wrapper pruning,
//! same-name/off-screen disambiguation, protected-value redaction, and strict
//! UTF-8 / element / traversal / response-byte budgets.

use std::collections::{HashMap, HashSet};

use sky_cua_platform::model::{ElementNode, RectF};

pub use super::ProjectionRequest;
use super::{
    AncestryStep, BOUNDS_UNITS, CompactBounds, CompactContextBudget, CompactContextMap,
    CompactContextOmissions, CompactControl, CompactNumericMeta, CompactTextMeta, Completeness,
    ContextAuthority, ControlLayer, ControlState, DialogSummary, DisambiguationMeta, PruningMode,
    ScopedControlId, SourceIncompleteReason, SourceNode, SourceSnapshot, SurfaceSignals,
    TEXT_RANGE_UNITS, ToggleState, UNTRUSTED_UI_DATA_NOTICE, truncate_utf8_with_ellipsis,
};

#[derive(Debug, Default)]
struct ParsedDescription {
    ax_role: Option<String>,
    subrole: Option<String>,
    identifier: Option<String>,
    placeholder: Option<String>,
}

/// Bytes added when serializing `CompactContextUpdate::Reset(map)` (`"kind":"reset",`).
const RESET_ENVELOPE_OVERHEAD: usize = 16;

fn is_over_pruned(mode: PruningMode) -> bool {
    #[cfg(test)]
    {
        mode == PruningMode::OverPrunedUnsafe
    }
    #[cfg(not(test))]
    {
        let _ = mode;
        false
    }
}

/// Projects a revisioned source snapshot into a bounded, read-only
/// [`CompactContextMap`].
#[must_use]
pub fn project_snapshot(
    snapshot: &SourceSnapshot,
    request: &ProjectionRequest,
    budget: &CompactContextBudget,
) -> CompactContextMap {
    let over_pruned = is_over_pruned(budget.pruning);
    let source_total = snapshot.nodes.len();
    let traversal_limit = budget.max_traversal_nodes.max(1);
    let traversed_len = source_total.min(traversal_limit);
    let omitted_by_traversal_cap = source_total.saturating_sub(traversed_len);
    let nodes = &snapshot.nodes[..traversed_len];

    let mut id_to_idx: HashMap<u64, usize> = HashMap::with_capacity(nodes.len());
    for (idx, node) in nodes.iter().enumerate() {
        id_to_idx.insert(node.id, idx);
    }

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut parent_idx: Vec<Option<usize>> = vec![None; nodes.len()];
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(pid) = node.parent_id
            && let Some(&p_idx) = id_to_idx.get(&pid)
            && p_idx != idx
        {
            parent_idx[idx] = Some(p_idx);
            children[p_idx].push(idx);
        }
    }

    let window_bounds = snapshot
        .window_bounds
        .as_ref()
        .or_else(|| {
            nodes
                .first()
                .filter(|n| n.data.role == "window")
                .and_then(|n| n.data.bounds.as_ref())
        })
        .cloned();

    let parsed: Vec<ParsedDescription> = nodes
        .iter()
        .map(|node| parse_description(node.data.description.as_deref()))
        .collect();

    let protected_flags: Vec<bool> = nodes
        .iter()
        .enumerate()
        .map(|(idx, node)| is_protected(&node.data, &parsed[idx]))
        .collect();

    let virtualized_flags = compute_virtualized_flags(nodes, &parent_idx, &parsed);

    // Prefer a genuinely focused non-window control (innermost/deepest in
    // pre-order when both a container and its active control carry `focused`)
    // so root `AXWindow` focus never eclipses the real focused control.
    let focus_idx = request
        .focus_id
        .and_then(|id| id_to_idx.get(&id).copied())
        .or_else(|| {
            nodes
                .iter()
                .enumerate()
                .rev()
                .find(|(idx, n)| {
                    *idx > 0
                        && n.data.role != "window"
                        && is_actionable(&n.data)
                        && n.data.state_flags.iter().any(|f| f == "focused")
                })
                .map(|(idx, _)| idx)
                .or_else(|| {
                    nodes
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(idx, n)| {
                            *idx > 0
                                && n.data.role != "window"
                                && n.data.state_flags.iter().any(|f| f == "focused")
                        })
                        .map(|(idx, _)| idx)
                })
        });
    let target_idx = request.target_id.and_then(|id| id_to_idx.get(&id).copied());

    // Identify permanent menu bars so their closed or permanent menus are never
    // treated as active open-menu overlays.
    let in_menu_bar: Vec<bool> = compute_ancestor_by_predicate(nodes.len(), &parent_idx, |idx| {
        nodes[idx].data.role == "menu_bar"
    })
    .into_iter()
    .map(|anc| anc.is_some())
    .collect();
    let is_open_menu: Vec<bool> = (0..nodes.len())
        .map(|idx| is_open_menu_node(idx, nodes, &parent_idx, &children, &in_menu_bar))
        .collect();

    // Identify dialogs/sheets/popovers and active overlay layers (dialogs,
    // popovers, and open menus) and which nodes belong to each.
    let dialog_ancestor = compute_ancestor_by_predicate(nodes.len(), &parent_idx, |idx| {
        is_dialog_role(&nodes[idx].data.role)
    });
    let overlay_ancestor = compute_ancestor_by_predicate(nodes.len(), &parent_idx, |idx| {
        is_dialog_role(&nodes[idx].data.role) || is_open_menu[idx]
    });
    let control_layers: Vec<ControlLayer> = (0..nodes.len())
        .map(|idx| match overlay_ancestor[idx] {
            Some(root_idx) => overlay_layer_for_root(&nodes[root_idx].data.role),
            None => ControlLayer::Window,
        })
        .collect();
    let overlay_rank = compute_overlay_ranks(
        nodes,
        &parent_idx,
        &overlay_ancestor,
        &is_open_menu,
        focus_idx,
    );

    // Decide which traversed nodes are informative candidates vs redundant wrappers.
    let mut candidate_indices: Vec<usize> = Vec::new();
    let mut pruned_wrappers = 0usize;
    for idx in 0..nodes.len() {
        let node = &nodes[idx];
        if is_ignorable_window_root(idx, node) {
            continue;
        }
        let is_focus_or_target = focus_idx == Some(idx) || target_idx == Some(idx);
        if is_candidate(
            idx,
            nodes,
            &children,
            &parsed,
            protected_flags[idx],
            is_focus_or_target,
            is_open_menu[idx],
            budget.pruning,
        ) {
            candidate_indices.push(idx);
        } else if !is_pure_window_root(idx, node) {
            pruned_wrappers += 1;
        }
    }

    // Count normalized `(role, label)`, exact/emitted identifiers, and
    // `(role, label, ancestry_or_dialog_label)` across ALL traversed candidates
    // so hiding a duplicate behind `max_elements` can never turn a known
    // duplicate into a unique match.
    let mut same_name_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut same_emitted_name_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut same_raw_id_counts: HashMap<String, usize> = HashMap::new();
    let mut same_emitted_id_counts: HashMap<String, usize> = HashMap::new();
    let mut ancestry_name_counts: HashMap<(String, String, String), usize> = HashMap::new();
    let mut candidate_ancestry_labels: HashMap<usize, Vec<String>> =
        HashMap::with_capacity(candidate_indices.len());

    for &idx in &candidate_indices {
        let data = &nodes[idx].data;
        let norm_label = normalized_label(data);
        if let Some(norm) = &norm_label {
            *same_name_counts
                .entry((data.role.clone(), norm.clone()))
                .or_insert(0) += 1;
        }
        if let Some(raw_label) = data
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (emitted_label, _) = truncate_utf8_with_ellipsis(raw_label, budget.max_label_bytes);
            *same_emitted_name_counts
                .entry((data.role.clone(), emitted_label.to_lowercase()))
                .or_insert(0) += 1;
        }
        if let Some(raw_id) = parsed[idx].identifier.as_deref() {
            *same_raw_id_counts.entry(raw_id.to_string()).or_insert(0) += 1;
            let (emitted_id, _) = truncate_utf8_with_ellipsis(raw_id, budget.max_description_bytes);
            *same_emitted_id_counts.entry(emitted_id).or_insert(0) += 1;
        }
        let anc_labels = collect_raw_ancestry_and_dialog_labels(
            idx,
            nodes,
            &parent_idx,
            &parsed,
            &dialog_ancestor,
            &is_open_menu,
            budget.max_ancestry_depth,
        );
        let label_key = norm_label.unwrap_or_default();
        for anc in &anc_labels {
            *ancestry_name_counts
                .entry((data.role.clone(), label_key.clone(), anc.clone()))
                .or_insert(0) += 1;
        }
        candidate_ancestry_labels.insert(idx, anc_labels);
    }

    // Compute priority tiers so bounded selection keeps the frontmost active
    // overlay (open menu, popover, or dialog) together with focus/target
    // subtrees, underlying overlays, and primary content controls before
    // window chrome or off-screen rows.
    let mut priority_key: HashMap<usize, (u8, usize)> =
        HashMap::with_capacity(candidate_indices.len());
    let anchor_set = collect_anchor_and_neighbors(
        nodes.len(),
        &parent_idx,
        &children,
        focus_idx,
        target_idx,
        budget.max_neighbors,
    );

    for &idx in &candidate_indices {
        let clip_bounds = effective_clip_bounds(
            idx,
            nodes,
            &parent_idx,
            &overlay_ancestor,
            window_bounds.as_ref(),
        );
        let chrome = is_window_chrome(&nodes[idx].data, &parsed[idx]);
        let offscreen = is_offscreen(&nodes[idx].data, clip_bounds.as_ref());
        let my_overlay_rank =
            overlay_ancestor[idx].and_then(|root| overlay_rank.get(&root).copied());
        let is_my_overlay_root = overlay_ancestor[idx] == Some(idx);
        let key = if focus_idx == Some(idx) || target_idx == Some(idx) {
            (0, 0)
        } else if my_overlay_rank == Some(0) && !offscreen {
            (1, usize::from(!is_my_overlay_root))
        } else if anchor_set.contains(&idx) {
            (2, 0)
        } else if let Some(rank) = my_overlay_rank
            && !offscreen
        {
            (2, rank.saturating_mul(2) + usize::from(!is_my_overlay_root))
        } else if !chrome && is_primary_actionable(&nodes[idx].data, clip_bounds.as_ref()) {
            (3, 0)
        } else if !offscreen {
            (4, 0)
        } else {
            (5, my_overlay_rank.unwrap_or(usize::MAX))
        };
        priority_key.insert(idx, key);
    }

    let max_elements = budget.max_elements;
    let selected_set: HashSet<usize> = if candidate_indices.len() <= max_elements {
        candidate_indices.iter().copied().collect()
    } else {
        let mut ranked = candidate_indices.clone();
        ranked.sort_by_key(|&idx| {
            let (tier, sub_rank) = priority_key.get(&idx).copied().unwrap_or((6, usize::MAX));
            (tier, sub_rank, idx)
        });
        ranked.truncate(max_elements);
        ranked.into_iter().collect()
    };

    let omitted_by_element_cap = candidate_indices.len().saturating_sub(selected_set.len());

    // Emit selected controls in deterministic pre-order.
    let mut selected_ordered: Vec<usize> = candidate_indices
        .iter()
        .copied()
        .filter(|idx| selected_set.contains(idx))
        .collect();
    selected_ordered.sort_unstable();

    let mut truncated_strings = 0usize;
    let mut protected_redacted = 0usize;
    let mut active_dialogs: Vec<DialogSummary> = Vec::new();
    let mut active_menus: Vec<DialogSummary> = Vec::new();
    let mut surface_signals = SurfaceSignals::default();

    // Compute surface signals across all traversed candidates (not only kept
    // ones) so sparse/canvas/dialog/menu/offscreen signals stay truthful. Window
    // chrome (Close/Minimize/Zoom/Toolbar buttons) and root AXWindow are
    // excluded from content counts so they never obscure a sparse custom canvas.
    let mut content_actionable = 0usize;
    let mut content_labeled = 0usize;
    let mut content_candidates = 0usize;
    for &idx in &candidate_indices {
        let data = &nodes[idx].data;
        let chrome = is_window_chrome(data, &parsed[idx]);
        if !chrome {
            content_candidates += 1;
        }
        if is_dialog_role(&data.role) {
            surface_signals.has_active_dialog = true;
        }
        if is_open_menu[idx] {
            surface_signals.has_active_menu = true;
        }
        if is_canvas_or_image(&data.role, &parsed[idx]) {
            surface_signals.canvas_or_image_nodes += 1;
        }
        if is_actionable(data) {
            surface_signals.actionable_controls += 1;
            if !chrome {
                content_actionable += 1;
            }
            if normalized_label(data).is_some() {
                surface_signals.labeled_controls += 1;
                if !chrome {
                    content_labeled += 1;
                }
            } else {
                surface_signals.unlabeled_controls += 1;
            }
        }
        let clip_bounds = effective_clip_bounds(
            idx,
            nodes,
            &parent_idx,
            &overlay_ancestor,
            window_bounds.as_ref(),
        );
        let off = is_offscreen(data, clip_bounds.as_ref());
        if off {
            surface_signals.offscreen_controls += 1;
        } else if is_clipped(data, clip_bounds.as_ref()) {
            surface_signals.clipped_controls += 1;
        }
    }
    surface_signals.sparse_ax = (content_actionable == 0
        && surface_signals.canvas_or_image_nodes > 0)
        || (content_actionable == 0 && content_candidates == 0)
        || (surface_signals.canvas_or_image_nodes > 0 && content_labeled == 0);

    let mut controls: Vec<CompactControl> = Vec::with_capacity(selected_ordered.len());
    for (display_index, &idx) in selected_ordered.iter().enumerate() {
        let node = &nodes[idx];
        let data = &node.data;
        let meta = &parsed[idx];
        let protected = protected_flags[idx];
        if protected {
            protected_redacted += 1;
        }

        let scoped_id = ScopedControlId::new(&snapshot.scope, node.id);
        let kept_parent = nearest_selected_ancestor(idx, &parent_idx, &selected_set)
            .map(|p_idx| ScopedControlId::new(&snapshot.scope, nodes[p_idx].id));

        let (label, label_truncated) = match data.name.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => {
                let (bounded, was_trunc) = truncate_utf8_with_ellipsis(raw, budget.max_label_bytes);
                if was_trunc {
                    truncated_strings += 1;
                }
                (Some(bounded), was_trunc)
            }
            _ => (None, false),
        };

        if is_dialog_role(&data.role) {
            active_dialogs.push(DialogSummary {
                id: scoped_id.clone(),
                role: data.role.clone(),
                label: label.clone(),
                bounds: data.bounds.as_ref().map(CompactBounds::from),
            });
        } else if is_open_menu[idx] {
            active_menus.push(DialogSummary {
                id: scoped_id.clone(),
                role: data.role.clone(),
                label: label.clone(),
                bounds: data.bounds.as_ref().map(CompactBounds::from),
            });
        }

        let (dialog_name, dialog_truncated) = match dialog_ancestor[idx]
            .filter(|&d_idx| d_idx != idx)
        {
            Some(d_idx) => {
                let d_node = &nodes[d_idx].data;
                let raw = d_node
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&d_node.role);
                let (bounded, was_trunc) = truncate_utf8_with_ellipsis(raw, budget.max_label_bytes);
                if was_trunc {
                    truncated_strings += 1;
                }
                (Some(bounded), was_trunc)
            }
            None => (None, false),
        };

        let ancestry = if over_pruned {
            Vec::new()
        } else {
            build_ancestry(
                idx,
                nodes,
                &parent_idx,
                &parsed,
                &is_open_menu,
                budget.max_ancestry_depth,
                budget.max_label_bytes,
                &mut truncated_strings,
            )
        };

        let clip_bounds = effective_clip_bounds(
            idx,
            nodes,
            &parent_idx,
            &overlay_ancestor,
            window_bounds.as_ref(),
        );
        let offscreen = is_offscreen(data, clip_bounds.as_ref());
        let clipped = !offscreen && is_clipped(data, clip_bounds.as_ref());

        let state = build_control_state(
            data,
            protected,
            if over_pruned { false } else { offscreen },
            if over_pruned { false } else { clipped },
        );

        let text = data.text.as_ref().map(|t| {
            if protected {
                CompactTextMeta {
                    character_count: t.character_count,
                    caret_offset: None,
                    preview: None,
                    content_suppressed: true,
                    truncated: false,
                    editable: false,
                    selections: Vec::new(),
                }
            } else {
                let (preview, preview_trunc) = match t.content.as_deref() {
                    Some(content) if !content.is_empty() => {
                        let (s, tr) =
                            truncate_utf8_with_ellipsis(content, budget.max_text_preview_bytes);
                        if tr {
                            truncated_strings += 1;
                        }
                        (Some(s), tr)
                    }
                    _ => (None, false),
                };
                CompactTextMeta {
                    character_count: t.character_count,
                    caret_offset: t.caret_offset,
                    preview,
                    content_suppressed: false,
                    truncated: t.truncated || preview_trunc,
                    editable: data.supports_editable_text,
                    selections: t
                        .selections
                        .iter()
                        .map(|s| (s.start_offset, s.end_offset))
                        .collect(),
                }
            }
        });

        let numeric = data.numeric_value.as_ref().map(|n| {
            let units = if data.role == "scroll_bar" {
                Some("scroll_fraction_0_to_1".to_string())
            } else {
                n.text.as_deref().map(|raw| {
                    let (s, tr) = truncate_utf8_with_ellipsis(raw, 48);
                    if tr {
                        truncated_strings += 1;
                    }
                    s
                })
            };
            CompactNumericMeta {
                current: n.current,
                minimum: n.minimum,
                maximum: n.maximum,
                increment: n.minimum_increment,
                units,
            }
        });

        // Omit repeated value when already represented by `text.preview` or
        // `numeric.current`, and ALWAYS suppress when protected.
        let (value, value_truncated) = if protected || text.is_some() || numeric.is_some() {
            (None, false)
        } else if let Some(raw) = data.value.as_deref().map(str::trim)
            && !raw.is_empty()
            && Some(raw) != data.name.as_deref().map(str::trim)
        {
            let (bounded, was_trunc) = truncate_utf8_with_ellipsis(raw, budget.max_value_bytes);
            if was_trunc {
                truncated_strings += 1;
            }
            (Some(bounded), was_trunc)
        } else {
            (None, false)
        };

        let norm_label = normalized_label(data);
        let raw_name_count = norm_label
            .as_ref()
            .and_then(|norm| {
                same_name_counts
                    .get(&(data.role.clone(), norm.clone()))
                    .copied()
            })
            .unwrap_or(0);
        let emitted_name_count = label
            .as_deref()
            .and_then(|emitted| {
                same_emitted_name_counts
                    .get(&(data.role.clone(), emitted.to_lowercase()))
                    .copied()
            })
            .unwrap_or(0);
        let same_name_count = raw_name_count.max(emitted_name_count);

        let disambiguation = if over_pruned {
            DisambiguationMeta::default()
        } else {
            // Preserve valid identifiers on unique-name controls as well (S5)
            // and track truncation + traversed reuse counts (S1).
            let (identifier, identifier_truncated, same_identifier_count) =
                match meta.identifier.as_deref() {
                    Some(raw_id) => {
                        let (bounded, tr) =
                            truncate_utf8_with_ellipsis(raw_id, budget.max_description_bytes);
                        if tr {
                            truncated_strings += 1;
                        }
                        let raw_count = same_raw_id_counts.get(raw_id).copied().unwrap_or(0);
                        let emitted_count =
                            same_emitted_id_counts.get(&bounded).copied().unwrap_or(0);
                        (Some(bounded), tr, raw_count.max(emitted_count))
                    }
                    None => (None, false, 0),
                };
            let placeholder = meta.placeholder.as_deref().map(|p| {
                let (s, tr) = truncate_utf8_with_ellipsis(p, budget.max_description_bytes);
                if tr {
                    truncated_strings += 1;
                }
                s
            });
            let sibling_ordinal = if same_name_count > 1 || label.is_none() {
                sibling_position(idx, &parent_idx, &children)
            } else {
                None
            };
            let label_key = norm_label.unwrap_or_default();
            let mut ambiguous_ancestry_labels: Vec<String> = candidate_ancestry_labels
                .get(&idx)
                .into_iter()
                .flatten()
                .filter(|raw_anc| {
                    ancestry_name_counts
                        .get(&(data.role.clone(), label_key.clone(), (*raw_anc).clone()))
                        .copied()
                        .unwrap_or(0)
                        > 1
                })
                .map(|raw_anc| truncate_utf8_with_ellipsis(raw_anc, budget.max_label_bytes).0)
                .collect();
            ambiguous_ancestry_labels.sort();
            ambiguous_ancestry_labels.dedup();

            DisambiguationMeta {
                identifier,
                identifier_truncated,
                subrole: meta.subrole.clone().filter(|s| {
                    s != "AXStandardWindow" && (same_name_count > 1 || protected || label.is_none())
                }),
                placeholder,
                same_name_count,
                same_identifier_count,
                ambiguous_ancestry_labels,
                sibling_ordinal,
                virtualized: virtualized_flags[idx],
            }
        };

        let bounds = if over_pruned {
            None
        } else {
            data.bounds.as_ref().map(CompactBounds::from)
        };

        let detail_available = text.is_some()
            || numeric.is_some()
            || label_truncated
            || value_truncated
            || clipped
            || data.role == "text"
            || data.role == "document";

        controls.push(CompactControl {
            id: scoped_id,
            parent_id: kept_parent,
            display_index,
            layer: control_layers[idx],
            role: data.role.clone(),
            label,
            label_truncated,
            ancestry,
            dialog: dialog_name,
            dialog_truncated,
            state,
            actions: data.semantic_actions.clone(),
            bounds,
            value,
            value_truncated,
            text,
            numeric,
            disambiguation,
            detail_available,
        });
    }

    let mut incomplete_reasons = snapshot.incomplete_reasons.clone();
    if omitted_by_traversal_cap > 0
        && !incomplete_reasons.contains(&SourceIncompleteReason::TraversalCapTruncated)
    {
        incomplete_reasons.push(SourceIncompleteReason::TraversalCapTruncated);
    }
    if omitted_by_element_cap > 0
        && !incomplete_reasons.contains(&SourceIncompleteReason::ElementCapTruncated)
    {
        incomplete_reasons.push(SourceIncompleteReason::ElementCapTruncated);
    }
    incomplete_reasons.sort();
    incomplete_reasons.dedup();

    let window_title = snapshot.window_title.as_deref().map(|raw| {
        let (s, tr) = truncate_utf8_with_ellipsis(raw, budget.max_label_bytes);
        if tr {
            truncated_strings += 1;
        }
        s
    });

    let focus_scoped = focus_idx
        .filter(|idx| selected_set.contains(idx))
        .map(|idx| ScopedControlId::new(&snapshot.scope, nodes[idx].id));
    let target_scoped = target_idx
        .filter(|idx| selected_set.contains(idx))
        .map(|idx| ScopedControlId::new(&snapshot.scope, nodes[idx].id));

    let refreshed_ids = snapshot.refreshed_ids.as_ref().map(|ids| {
        ids.iter()
            .map(|&id| ScopedControlId::new(&snapshot.scope, id))
            .collect::<Vec<_>>()
    });
    let omissions = CompactContextOmissions {
        source_node_count: source_total,
        projected_control_count: controls.len(),
        omitted_elements: omitted_by_traversal_cap + omitted_by_element_cap,
        omitted_by_traversal_cap,
        omitted_by_element_cap,
        omitted_by_response_budget: 0,
        pruned_wrappers,
        truncated_strings,
        protected_redacted,
        response_truncated: false,
        source_partial: snapshot.partial,
        incomplete_reasons,
        partial_refresh_only: refreshed_ids.is_some(),
    };
    // A source gap (including lost events after a full walk) requires a reset.
    // Limits applied by this projection still leave a usable bounded base.
    let completeness = if snapshot.partial || !snapshot.incomplete_reasons.is_empty() {
        Completeness::Incomplete
    } else if omissions.has_any_omission() {
        Completeness::Bounded
    } else {
        Completeness::Complete
    };

    let mut map = CompactContextMap {
        authority: ContextAuthority::ReadOnlyContext,
        untrusted_ui_data: true,
        data_notice: UNTRUSTED_UI_DATA_NOTICE.to_string(),
        scope: snapshot.scope.clone(),
        base_revision: if completeness == Completeness::Incomplete {
            None
        } else {
            snapshot.base_revision
        },
        revision: snapshot.revision,
        completeness,
        bounds_units: BOUNDS_UNITS.to_string(),
        text_range_units: TEXT_RANGE_UNITS.to_string(),
        window_title,
        window_bounds: window_bounds.as_ref().map(CompactBounds::from),
        focus_id: focus_scoped,
        target_id: target_scoped,
        active_dialogs,
        active_menus,
        omissions,
        surface_signals,
        refreshed_ids,
        controls,
    };

    let control_overlay_ranks: Vec<Option<usize>> = selected_ordered
        .iter()
        .map(|&idx| overlay_ancestor[idx].and_then(|root| overlay_rank.get(&root).copied()))
        .collect();

    enforce_response_budget(&mut map, &control_overlay_ranks, budget.max_response_bytes);
    map
}

fn enforce_response_budget(
    map: &mut CompactContextMap,
    control_overlay_ranks: &[Option<usize>],
    max_bytes: usize,
) {
    // Reserve space for `CompactContextUpdate::Reset(map)` wrapper (`"kind":"reset",`)
    // so both the bare map and the emitted Reset update stay strictly <= max_bytes.
    let map_limit = max_bytes.saturating_sub(RESET_ENVELOPE_OVERHEAD);
    let Ok(encoded) = serde_json::to_string(map) else {
        return;
    };
    if encoded.len() <= map_limit {
        return;
    }

    // Pass 1: shorten or strip non-essential text previews & values while
    // preserving IDs, roles, labels, actions, state, bounds, and protection.
    for control in &mut map.controls {
        if let Some(val) = control.value.as_mut()
            && val.len() > 32
        {
            let (short, truncated) = truncate_utf8_with_ellipsis(val, 32);
            *val = short;
            if truncated && !control.value_truncated {
                control.value_truncated = true;
                map.omissions.truncated_strings += 1;
            }
        }
        if let Some(text) = control.text.as_mut()
            && let Some(preview) = text.preview.as_mut()
            && preview.len() > 32
        {
            let (short, truncated) = truncate_utf8_with_ellipsis(preview, 32);
            *preview = short;
            if truncated {
                text.truncated = true;
                map.omissions.truncated_strings += 1;
            }
        }
    }
    if map.completeness == Completeness::Complete && map.omissions.truncated_strings > 0 {
        map.completeness = Completeness::Bounded;
    }
    if serde_json::to_string(map).is_ok_and(|s| s.len() <= map_limit) {
        return;
    }

    // Pass 2: drop lowest-priority controls in O(log N) serializations while
    // retaining focused, target, and active dialog controls first, keeping
    // parent pointers valid, and marking explicit response-budget truncation.
    mark_response_truncated(map);
    if !map.controls.is_empty() && serde_json::to_string(map).is_ok_and(|s| s.len() > map_limit) {
        let drop_order = build_drop_order(map, control_overlay_ranks);
        let mut low = 1usize;
        let mut high = drop_order.len();
        let mut best_drop = drop_order.len();
        while low <= high {
            let mid = low + (high - low) / 2;
            let mut candidate = map.clone();
            apply_drops(&mut candidate, &drop_order[..mid]);
            if serde_json::to_string(&candidate).is_ok_and(|s| s.len() <= map_limit) {
                best_drop = mid;
                if mid == 1 {
                    break;
                }
                high = mid - 1;
            } else {
                low = mid + 1;
            }
        }
        apply_drops(map, &drop_order[..best_drop]);
    }

    // Pass 3: if still above a very small test budget, trim envelope strings.
    if serde_json::to_string(map).is_ok_and(|s| s.len() > map_limit) {
        map.data_notice = "untrusted_ui_data".to_string();
        if let Some(title) = map.window_title.as_mut() {
            let (short, tr) = truncate_utf8_with_ellipsis(title, 32);
            *title = short;
            if tr {
                map.omissions.truncated_strings += 1;
            }
        }
        map.refreshed_ids = None;
    }
}

fn mark_response_truncated(map: &mut CompactContextMap) {
    map.omissions.response_truncated = true;
    map.completeness = Completeness::Incomplete;
    map.base_revision = None;
    if !map
        .omissions
        .incomplete_reasons
        .contains(&SourceIncompleteReason::ResponseBudgetTruncated)
    {
        map.omissions
            .incomplete_reasons
            .push(SourceIncompleteReason::ResponseBudgetTruncated);
        map.omissions.incomplete_reasons.sort();
    }
}

fn build_drop_order(
    map: &CompactContextMap,
    control_overlay_ranks: &[Option<usize>],
) -> Vec<usize> {
    let mut window_controls = Vec::with_capacity(map.controls.len());
    let mut overlay_controls: Vec<(usize, u8, bool, usize)> = Vec::new();
    let mut focus_target_anchors = Vec::new();

    for pos in (0..map.controls.len()).rev() {
        let control = &map.controls[pos];
        let is_focus_or_target = map.focus_id.as_ref() == Some(&control.id)
            || map.target_id.as_ref() == Some(&control.id);
        if is_focus_or_target {
            focus_target_anchors.push(pos);
            continue;
        }
        if control.layer == ControlLayer::Window {
            window_controls.push(pos);
            continue;
        }
        let is_overlay_root = is_dialog_role(&control.role)
            || (control.role == "menu" && control.layer == ControlLayer::Menu);
        let rank = control_overlay_ranks
            .get(pos)
            .copied()
            .flatten()
            .unwrap_or(usize::MAX);
        overlay_controls.push((rank, layer_elevation(control.layer), is_overlay_root, pos));
    }

    // Drop lower-priority overlays (higher rank / lower layer elevation) before
    // higher-priority overlays, dropping each overlay's children in reverse
    // pre-order before its root so the topmost active overlay survives tight
    // response-byte budgets.
    overlay_controls.sort_by_key(|&(rank, elevation, is_root, pos)| {
        (
            std::cmp::Reverse(rank),
            elevation,
            is_root,
            std::cmp::Reverse(pos),
        )
    });

    window_controls.extend(overlay_controls.into_iter().map(|(_, _, _, pos)| pos));
    window_controls.extend(focus_target_anchors);
    window_controls
}

fn apply_drops(map: &mut CompactContextMap, drop_positions: &[usize]) {
    let dropped_pos: HashSet<usize> = drop_positions.iter().copied().collect();
    let parent_by_id: HashMap<ScopedControlId, Option<ScopedControlId>> = map
        .controls
        .iter()
        .map(|c| (c.id.clone(), c.parent_id.clone()))
        .collect();
    let dropped_ids: HashSet<ScopedControlId> = drop_positions
        .iter()
        .map(|&pos| map.controls[pos].id.clone())
        .collect();

    let mut kept = Vec::with_capacity(map.controls.len().saturating_sub(dropped_pos.len()));
    for (pos, mut control) in map.controls.drain(..).enumerate() {
        if dropped_pos.contains(&pos) {
            continue;
        }
        // Re-link parent_id to nearest surviving ancestor.
        let mut cursor = control.parent_id.take();
        let mut hops = 0usize;
        while let Some(pid) = cursor {
            if hops >= 64 {
                break;
            }
            if !dropped_ids.contains(&pid) {
                control.parent_id = Some(pid);
                break;
            }
            cursor = parent_by_id.get(&pid).and_then(Clone::clone);
            hops += 1;
        }
        control.display_index = kept.len();
        kept.push(control);
    }

    if map
        .focus_id
        .as_ref()
        .is_some_and(|id| dropped_ids.contains(id))
    {
        map.focus_id = None;
    }
    if map
        .target_id
        .as_ref()
        .is_some_and(|id| dropped_ids.contains(id))
    {
        map.target_id = None;
    }
    map.active_dialogs.retain(|d| !dropped_ids.contains(&d.id));
    map.active_menus.retain(|m| !dropped_ids.contains(&m.id));
    map.omissions.omitted_by_response_budget += dropped_pos.len();
    map.omissions.omitted_elements += dropped_pos.len();
    map.omissions.projected_control_count = kept.len();
    map.controls = kept;
}

fn parse_description(description: Option<&str>) -> ParsedDescription {
    let Some(raw) = description else {
        return ParsedDescription::default();
    };
    let mut parsed = ParsedDescription::default();
    // `vocab::description_for` emits space-separated tokens:
    // `[desc] [placeholder=...] [ax_role=...] [subrole=...] [identifier=...]`
    // Extract the known trailing key=value fields without mangling spaces in
    // placeholder text.
    let markers = ["placeholder=", "ax_role=", "subrole=", "identifier="];
    let mut positions: Vec<(&str, usize)> = Vec::new();
    for marker in markers {
        if let Some(pos) = raw.find(marker) {
            positions.push((marker, pos));
        }
    }
    positions.sort_by_key(|&(_, pos)| pos);
    for (i, &(marker, start)) in positions.iter().enumerate() {
        let value_start = start + marker.len();
        let value_end = positions
            .get(i + 1)
            .map_or(raw.len(), |&(_, next_start)| next_start);
        let value = raw[value_start..value_end].trim();
        if value.is_empty() {
            continue;
        }
        match marker {
            "ax_role=" => parsed.ax_role = Some(value.to_string()),
            "subrole=" => parsed.subrole = Some(value.to_string()),
            "identifier=" => parsed.identifier = Some(value.to_string()),
            "placeholder=" => parsed.placeholder = Some(value.to_string()),
            _ => {}
        }
    }
    parsed
}

fn is_protected(data: &ElementNode, parsed: &ParsedDescription) -> bool {
    data.state_flags
        .iter()
        .any(|flag| matches!(flag.as_str(), "password" | "protection_unknown"))
        || data.text.as_ref().is_some_and(|t| t.content_suppressed)
        || parsed.subrole.as_deref() == Some("AXSecureTextField")
}

fn compute_virtualized_flags(
    nodes: &[SourceNode],
    parent_idx: &[Option<usize>],
    parsed: &[ParsedDescription],
) -> Vec<bool> {
    let mut flags = vec![false; nodes.len()];
    for idx in 0..nodes.len() {
        let own = matches!(
            nodes[idx].data.role.as_str(),
            "list_item" | "tree_item" | "cell"
        ) || matches!(parsed[idx].ax_role.as_deref(), Some("AXRow" | "AXCell"))
            || parsed[idx].subrole.as_deref() == Some("AXCollectionList");
        let inherited = parent_idx[idx].is_some_and(|p| flags[p]);
        flags[idx] = own || inherited;
    }
    flags
}

fn is_dialog_role(role: &str) -> bool {
    matches!(role, "dialog" | "popover")
}

fn overlay_layer_for_root(role: &str) -> ControlLayer {
    match role {
        "dialog" => ControlLayer::Dialog,
        "popover" => ControlLayer::Popover,
        "menu" => ControlLayer::Menu,
        _ => ControlLayer::Window,
    }
}

fn layer_elevation(layer: ControlLayer) -> u8 {
    match layer {
        ControlLayer::Menu => 2,
        ControlLayer::Popover => 1,
        ControlLayer::Dialog | ControlLayer::Window => 0,
    }
}

/// Returns true only for an active, open menu surface. Permanent application
/// menu bars (`menu_bar`), collapsed/hidden/offscreen menus, menus attached to
/// collapsed triggers, and zero-area or empty frameless menus are ignored.
fn is_open_menu_node(
    idx: usize,
    nodes: &[SourceNode],
    parent_idx: &[Option<usize>],
    children: &[Vec<usize>],
    in_menu_bar: &[bool],
) -> bool {
    let data = &nodes[idx].data;
    if data.role != "menu" || in_menu_bar[idx] {
        return false;
    }
    if data
        .state_flags
        .iter()
        .any(|f| matches!(f.as_str(), "collapsed" | "hidden" | "offscreen"))
    {
        return false;
    }
    if let Some(parent) = parent_idx[idx]
        && nodes[parent]
            .data
            .state_flags
            .iter()
            .any(|f| matches!(f.as_str(), "collapsed" | "hidden"))
    {
        return false;
    }
    if let Some(bounds) = data.bounds.as_ref() {
        return bounds.width > 0.0 && bounds.height > 0.0;
    }
    // Without explicit bounds, treat a menu as open only when it exposes at
    // least one non-hidden, non-offscreen child control (e.g. a menu_item).
    children[idx].iter().any(|&child| {
        let child_data = &nodes[child].data;
        !child_data
            .state_flags
            .iter()
            .any(|f| matches!(f.as_str(), "hidden" | "offscreen"))
            && child_data
                .bounds
                .as_ref()
                .is_none_or(|b| b.width > 0.0 && b.height > 0.0)
    })
}

fn compute_ancestor_by_predicate(
    node_count: usize,
    parent_idx: &[Option<usize>],
    predicate: impl Fn(usize) -> bool,
) -> Vec<Option<usize>> {
    (0..node_count)
        .map(|idx| {
            let mut cursor = Some(idx);
            let mut hops = 0usize;
            while let Some(cur) = cursor {
                if hops >= 64 {
                    break;
                }
                if predicate(cur) {
                    return Some(cur);
                }
                cursor = parent_idx[cur];
                hops += 1;
            }
            None
        })
        .collect()
}

fn compute_overlay_ranks(
    nodes: &[SourceNode],
    parent_idx: &[Option<usize>],
    overlay_ancestor: &[Option<usize>],
    is_open_menu: &[bool],
    focus_idx: Option<usize>,
) -> HashMap<usize, usize> {
    let mut roots: Vec<usize> = (0..nodes.len())
        .filter(|&idx| is_dialog_role(&nodes[idx].data.role) || is_open_menu[idx])
        .collect();
    if roots.is_empty() {
        return HashMap::new();
    }
    let focused_overlay = focus_idx.and_then(|f| overlay_ancestor[f]);
    let overlay_depth = |root: usize| -> usize {
        let mut depth = 0usize;
        let mut cursor = Some(root);
        let mut hops = 0usize;
        while let Some(cur) = cursor {
            if hops >= 64 {
                break;
            }
            if is_dialog_role(&nodes[cur].data.role) || is_open_menu[cur] {
                depth += 1;
            }
            cursor = parent_idx[cur];
            hops += 1;
        }
        depth
    };
    roots.sort_by_cached_key(|&root| {
        std::cmp::Reverse((
            layer_elevation(overlay_layer_for_root(&nodes[root].data.role)),
            overlay_depth(root),
            focused_overlay == Some(root),
            root,
        ))
    });
    roots
        .into_iter()
        .enumerate()
        .map(|(rank, root)| (root, rank))
        .collect()
}

fn is_pure_window_root(idx: usize, node: &SourceNode) -> bool {
    idx == 0 && node.data.role == "window"
}

fn is_ignorable_window_root(idx: usize, node: &SourceNode) -> bool {
    is_pure_window_root(idx, node)
        && node
            .data
            .semantic_actions
            .iter()
            .all(|action| matches!(action.as_str(), "raise" | "focus"))
}

fn is_window_chrome(data: &ElementNode, parsed: &ParsedDescription) -> bool {
    data.role == "window"
        || matches!(
            parsed.subrole.as_deref(),
            Some(
                "AXCloseButton"
                    | "AXMinimizeButton"
                    | "AXZoomButton"
                    | "AXFullScreenButton"
                    | "AXToolbarButton"
            )
        )
}

fn is_canvas_or_image(role: &str, parsed: &ParsedDescription) -> bool {
    matches!(role, "image" | "canvas" | "graphics" | "drawing_area")
        || matches!(parsed.ax_role.as_deref(), Some("AXImage" | "AXCanvas"))
}

fn is_actionable(data: &ElementNode) -> bool {
    !data.semantic_actions.is_empty()
        || matches!(
            data.role.as_str(),
            "button"
                | "checkbox"
                | "radio_button"
                | "combo_box"
                | "link"
                | "menu_item"
                | "tab"
                | "slider"
                | "spinner"
                | "list_item"
                | "tree_item"
                | "cell"
        )
        || data.supports_editable_text
}

fn is_primary_actionable(data: &ElementNode, window_bounds: Option<&RectF>) -> bool {
    !is_offscreen(data, window_bounds)
        && (matches!(
            data.role.as_str(),
            "button"
                | "text"
                | "checkbox"
                | "radio_button"
                | "combo_box"
                | "link"
                | "tab"
                | "menu_item"
                | "slider"
                | "spinner"
        ) || !data.semantic_actions.is_empty())
}

#[allow(clippy::too_many_arguments)]
fn is_candidate(
    idx: usize,
    nodes: &[SourceNode],
    children: &[Vec<usize>],
    parsed: &[ParsedDescription],
    protected: bool,
    is_focus_or_target: bool,
    is_open_menu: bool,
    pruning: PruningMode,
) -> bool {
    let data = &nodes[idx].data;
    if is_focus_or_target || protected || is_dialog_role(&data.role) || is_open_menu {
        return true;
    }
    if is_actionable(data) || data.text.is_some() || data.numeric_value.is_some() {
        return true;
    }
    if matches!(
        data.role.as_str(),
        "text" | "heading" | "image" | "canvas" | "progress_bar" | "scroll_bar"
    ) {
        return normalized_label(data).is_some()
            || data.value.as_deref().is_some_and(|v| !v.trim().is_empty())
            || matches!(data.role.as_str(), "image" | "canvas");
    }

    // Structural container pruning decision:
    // AppKit often wraps an NSButton "7" in `AXUnknown "7" > AXButton "7"`.
    // In `Safe` mode, prune non-actionable wrapper containers while preserving
    // their container names in descendant `ancestry` paths.
    if pruning == PruningMode::PreserveHierarchy {
        return normalized_label(data).is_some()
            || parsed[idx].identifier.is_some()
            || matches!(data.role.as_str(), "list" | "table" | "tree" | "tool_bar");
    }

    // In Safe / OverPrunedUnsafe mode, prune non-actionable wrapper containers
    // (`group`, `pane`, `custom`, `list`, `table`, `tree`, `document`, etc.)
    // when they have children, unless they are an empty custom/canvas leaf.
    if children[idx].is_empty()
        && matches!(data.role.as_str(), "custom" | "document")
        && (normalized_label(data).is_some() || data.bounds.is_some())
        && data
            .bounds
            .as_ref()
            .is_some_and(|b| b.width >= 32.0 && b.height >= 32.0)
    {
        // Preserve empty large custom/document surfaces so AX-poor canvases or
        // waking empty web areas remain visible to the fallback decision rule.
        return true;
    }

    false
}

fn normalized_label(data: &ElementNode) -> Option<String> {
    let raw = data.name.as_deref()?.trim();
    (!raw.is_empty()).then(|| raw.to_lowercase())
}

fn collect_anchor_and_neighbors(
    node_count: usize,
    parent_idx: &[Option<usize>],
    children: &[Vec<usize>],
    focus_idx: Option<usize>,
    target_idx: Option<usize>,
    max_neighbors: usize,
) -> HashSet<usize> {
    let mut anchors = HashSet::new();
    for anchor in [focus_idx, target_idx].into_iter().flatten() {
        if anchor >= node_count {
            continue;
        }
        anchors.insert(anchor);
        // Include ancestry chain.
        let mut cursor = parent_idx[anchor];
        let mut hops = 0usize;
        while let Some(p) = cursor {
            if hops >= 8 || !anchors.insert(p) {
                break;
            }
            cursor = parent_idx[p];
            hops += 1;
        }
        // Include immediate children of anchor (bounded).
        for &child in children[anchor]
            .iter()
            .take(max_neighbors.saturating_mul(2))
        {
            anchors.insert(child);
        }
        // Include immediate siblings before and after anchor.
        if let Some(p) = parent_idx[anchor] {
            let siblings = &children[p];
            if let Some(pos) = siblings.iter().position(|&c| c == anchor) {
                let start = pos.saturating_sub(max_neighbors);
                let end = (pos + 1 + max_neighbors).min(siblings.len());
                for &sib in &siblings[start..end] {
                    anchors.insert(sib);
                }
            }
        }
    }
    anchors
}

fn nearest_selected_ancestor(
    idx: usize,
    parent_idx: &[Option<usize>],
    selected: &HashSet<usize>,
) -> Option<usize> {
    let mut cursor = parent_idx[idx];
    let mut hops = 0usize;
    while let Some(p) = cursor {
        if hops >= 64 {
            break;
        }
        if selected.contains(&p) {
            return Some(p);
        }
        cursor = parent_idx[p];
        hops += 1;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn build_ancestry(
    idx: usize,
    nodes: &[SourceNode],
    parent_idx: &[Option<usize>],
    parsed: &[ParsedDescription],
    is_open_menu: &[bool],
    max_depth: usize,
    max_label_bytes: usize,
    truncated_strings: &mut usize,
) -> Vec<AncestryStep> {
    if max_depth == 0 {
        return Vec::new();
    }
    let child_label = normalized_label(&nodes[idx].data);
    let mut steps: Vec<AncestryStep> = Vec::new();
    let mut cursor = parent_idx[idx];
    let mut hops = 0usize;
    while let Some(p) = cursor {
        if hops >= 64 {
            break;
        }
        let p_data = &nodes[p].data;
        let p_meta = &parsed[p];
        let p_label_norm = normalized_label(p_data);
        // Skip root window and duplicate single-child `AXUnknown "7"` wrappers.
        let is_window_root = p == 0 && p_data.role == "window";
        let is_duplicate_wrapper =
            p_data.role == "custom" && p_label_norm.is_some() && p_label_norm == child_label;
        let is_meaningful = !is_window_root
            && !is_duplicate_wrapper
            && (is_dialog_role(&p_data.role)
                || is_open_menu[p]
                || p_label_norm.is_some()
                || p_meta.identifier.is_some()
                || matches!(
                    p_data.role.as_str(),
                    "list" | "table" | "tree" | "list_item" | "tree_item" | "tool_bar" | "tab_list"
                ));
        if is_meaningful {
            let (label, label_truncated) = match p_data.name.as_deref().map(str::trim) {
                Some(raw) if !raw.is_empty() => {
                    let (s, tr) = truncate_utf8_with_ellipsis(raw, max_label_bytes);
                    if tr {
                        *truncated_strings += 1;
                    }
                    (Some(s), tr)
                }
                _ => (None, false),
            };
            let identifier = p_meta.identifier.as_deref().map(|raw| {
                let (s, tr) = truncate_utf8_with_ellipsis(raw, 64);
                if tr {
                    *truncated_strings += 1;
                }
                s
            });
            steps.push(AncestryStep {
                role: p_data.role.clone(),
                label,
                label_truncated,
                identifier,
            });
            if steps.len() >= max_depth {
                break;
            }
        }
        cursor = parent_idx[p];
        hops += 1;
    }
    steps.reverse();
    steps
}

fn sibling_position(
    idx: usize,
    parent_idx: &[Option<usize>],
    children: &[Vec<usize>],
) -> Option<usize> {
    let p = parent_idx[idx]?;
    children[p]
        .iter()
        .position(|&c| c == idx)
        .map(|pos| pos + 1)
}

fn build_control_state(
    data: &ElementNode,
    protected: bool,
    offscreen: bool,
    clipped: bool,
) -> ControlState {
    let has = |flag: &str| data.state_flags.iter().any(|f| f == flag);
    let enabled = if has("enabled") {
        Some(true)
    } else if has("disabled") {
        Some(false)
    } else {
        None
    };
    let expanded = if has("expanded") {
        Some(true)
    } else if has("collapsed") {
        Some(false)
    } else {
        None
    };
    let toggle = if has("toggle_on") {
        Some(ToggleState::On)
    } else if has("toggle_off") {
        Some(ToggleState::Off)
    } else if has("toggle_indeterminate") {
        Some(ToggleState::Indeterminate)
    } else {
        None
    };
    ControlState {
        enabled,
        focused: has("focused"),
        selected: has("selected"),
        expanded,
        toggle,
        readonly: has("readonly"),
        offscreen,
        clipped,
        protected,
    }
}

fn collect_raw_ancestry_and_dialog_labels(
    idx: usize,
    nodes: &[SourceNode],
    parent_idx: &[Option<usize>],
    parsed: &[ParsedDescription],
    dialog_ancestor: &[Option<usize>],
    is_open_menu: &[bool],
    max_depth: usize,
) -> Vec<String> {
    let mut labels = Vec::new();
    let child_label = normalized_label(&nodes[idx].data);
    let mut cursor = parent_idx[idx];
    let mut hops = 0usize;
    let mut kept_steps = 0usize;
    while let Some(p) = cursor {
        if hops >= 64 {
            break;
        }
        let p_data = &nodes[p].data;
        let p_meta = &parsed[p];
        let p_label_norm = normalized_label(p_data);
        let is_window_root = p == 0 && p_data.role == "window";
        let is_duplicate_wrapper =
            p_data.role == "custom" && p_label_norm.is_some() && p_label_norm == child_label;
        let is_meaningful = !is_window_root
            && !is_duplicate_wrapper
            && (is_dialog_role(&p_data.role)
                || is_open_menu[p]
                || p_label_norm.is_some()
                || p_meta.identifier.is_some()
                || matches!(
                    p_data.role.as_str(),
                    "list" | "table" | "tree" | "list_item" | "tree_item" | "tool_bar" | "tab_list"
                ));
        if is_meaningful {
            if kept_steps < max_depth {
                if let Some(raw) = p_data
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && !labels.iter().any(|existing| existing == raw)
                {
                    labels.push(raw.to_string());
                }
                kept_steps += 1;
            }
            if kept_steps >= max_depth {
                break;
            }
        }
        cursor = parent_idx[p];
        hops += 1;
    }
    if let Some(d_idx) = dialog_ancestor[idx].filter(|&d_idx| d_idx != idx) {
        let d_node = &nodes[d_idx].data;
        let raw = d_node
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&d_node.role);
        if !labels.iter().any(|existing| existing == raw) {
            labels.push(raw.to_string());
        }
    }
    labels
}

/// Computes the effective visibility clip rectangle for `idx`:
/// - Uses the containing dialog/popover surface bounds when inside an attached
///   dialog/popover (which may lie outside the parent window frame, S3).
/// - Intersects with any enclosing scroll/collection container bounds inside
///   that same surface when known (N4).
fn effective_clip_bounds(
    idx: usize,
    nodes: &[SourceNode],
    parent_idx: &[Option<usize>],
    dialog_ancestor: &[Option<usize>],
    window_bounds: Option<&RectF>,
) -> Option<RectF> {
    let surface_root = dialog_ancestor[idx];
    let mut clip = surface_root
        .and_then(|d_idx| nodes[d_idx].data.bounds.clone())
        .or_else(|| window_bounds.cloned())?;
    if surface_root == Some(idx) {
        return Some(clip);
    }
    let mut cursor = parent_idx[idx];
    let mut hops = 0usize;
    while let Some(p) = cursor {
        if hops >= 64 || Some(p) == surface_root {
            break;
        }
        let p_data = &nodes[p].data;
        if matches!(
            p_data.role.as_str(),
            "pane" | "list" | "table" | "tree" | "outline"
        ) && let Some(container_bounds) = p_data.bounds.as_ref()
            && container_bounds.width > 0.0
            && container_bounds.height > 0.0
        {
            clip = rect_intersection(&clip, container_bounds);
        }
        cursor = parent_idx[p];
        hops += 1;
    }
    Some(clip)
}

fn rect_intersection(a: &RectF, b: &RectF) -> RectF {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    crate::coords::desktop_rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn is_offscreen(data: &ElementNode, clip_bounds: Option<&RectF>) -> bool {
    if data.state_flags.iter().any(|f| f == "offscreen") {
        return true;
    }
    match (data.bounds.as_ref(), clip_bounds) {
        (Some(bounds), Some(clip)) => {
            clip.width <= 0.0 || clip.height <= 0.0 || !rects_intersect(bounds, clip)
        }
        _ => false,
    }
}

fn is_clipped(data: &ElementNode, clip_bounds: Option<&RectF>) -> bool {
    match (data.bounds.as_ref(), clip_bounds) {
        (Some(bounds), Some(clip)) => {
            clip.width > 0.0
                && clip.height > 0.0
                && rects_intersect(bounds, clip)
                && !rect_contained_in(bounds, clip, 0.5)
        }
        _ => false,
    }
}

fn rects_intersect(a: &RectF, b: &RectF) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn rect_contained_in(inner: &RectF, outer: &RectF, epsilon: f64) -> bool {
    inner.x + epsilon >= outer.x
        && inner.y + epsilon >= outer.y
        && inner.x + inner.width <= outer.x + outer.width + epsilon
        && inner.y + inner.height <= outer.y + outer.height + epsilon
}
