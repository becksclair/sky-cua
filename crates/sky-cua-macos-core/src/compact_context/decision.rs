//! Deterministic client decision rule over a compact control map.
//!
//! Prefers a unique, current, visible semantic control. Requests a narrow
//! detail read or fresh scoped image for sparse, clipped, canvas, unlabeled,
//! ambiguous, or stale content. Stops for disambiguation when no unique target
//! is provable. Never substitutes a similar label or a prior coordinate.

use serde::{Deserialize, Serialize};

use super::{
    BOUNDS_UNITS, CompactBounds, CompactContextMap, CompactControl, Completeness,
    ControlDetailQuery, ControlLayer, DEFAULT_DETAIL_MAX_RANGE_UTF16, DetailAttribute, ScopeKey,
    ScopedControlId, SourceIncompleteReason,
};

/// Exact, non-fuzzy target selection criteria supplied by an operator/client.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Exact trimmed label match. Similar labels are never substituted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Exact container/ancestry or dialog label to disambiguate equal-label controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ancestry_label: Option<String>,
    /// Optional interaction layer filter (`window`, `dialog`, `popover`, or `menu`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<ControlLayer>,
    /// Exact disambiguation identifier (e.g. AXIdentifier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// Exact required semantic action (e.g. `"click"`, `"activate"`, `"set_value"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_action: Option<String>,
    /// Require unclipped/untruncated text before deciding.
    #[serde(default)]
    pub require_full_text: bool,
    /// Require the matched control to be on-screen and unclipped.
    #[serde(default = "default_true")]
    pub require_onscreen: bool,
}

fn default_true() -> bool {
    true
}

impl ControlQuery {
    #[must_use]
    pub fn by_label(role: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            role: Some(role.into()),
            label: Some(label.into()),
            ancestry_label: None,
            layer: None,
            identifier: None,
            required_action: None,
            require_full_text: false,
            require_onscreen: true,
        }
    }

    #[must_use]
    pub fn with_ancestry(mut self, ancestry_label: impl Into<String>) -> Self {
        self.ancestry_label = Some(ancestry_label.into());
        self
    }

    #[must_use]
    pub fn with_layer(mut self, layer: ControlLayer) -> Self {
        self.layer = Some(layer);
        self
    }

    #[must_use]
    pub fn with_identifier(mut self, identifier: impl Into<String>) -> Self {
        self.identifier = Some(identifier.into());
        self
    }

    #[must_use]
    pub fn with_action(mut self, action: impl Into<String>) -> Self {
        self.required_action = Some(action.into());
        self
    }

    #[must_use]
    pub fn requiring_full_text(mut self) -> Self {
        self.require_full_text = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailReason {
    TruncatedText,
    TruncatedLabelOrValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFallbackReason {
    AxPoorCanvas,
    SparseSurface,
    UnlabeledControl,
    ClippedControl,
    OffscreenControl,
    TruncatedSurface,
    OmittedByBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    ForeignScope,
    RevisionMismatch,
    IncompleteObservation,
    BrowserTreeWaking,
    TargetNotRefreshed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisambiguationReason {
    EqualLabelsMultipleMatches,
    AmbiguousWithOmittedSibling,
    TruncatedDisambiguator,
    NoExactMatch,
    ControlDisabled,
    ProtectedContentRedacted,
    InsufficientQuery,
}

/// Decision produced by [`decide_target`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum TargetDecision {
    /// One unique, current, visible semantic control matched cleanly.
    UseControl {
        id: ScopedControlId,
        display_index: usize,
        revision: u64,
    },
    /// One unique current control matched, but narrow detail must be read first.
    RequestDetail {
        id: ScopedControlId,
        revision: u64,
        query: ControlDetailQuery,
        reason: DetailReason,
    },
    /// Semantic context is sparse, canvas-only, unlabeled, clipped, off-screen,
    /// or permanently capped by budget: request a fresh scoped image (with
    /// optional crop bounds in desktop points).
    RequestScopedImage {
        reason: ImageFallbackReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        crop_bounds: Option<CompactBounds>,
        units: String,
    },
    /// Context is transiently stale, foreign, waking, incomplete, or not
    /// refreshed on this partial pull: resync or refresh the target before using.
    RequestResync {
        reason: ResyncReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_id: Option<ScopedControlId>,
    },
    /// No unique target is provable: stop for explicit disambiguation.
    StopForDisambiguation {
        candidates: Vec<ScopedControlId>,
        reason: DisambiguationReason,
    },
}

/// Evaluates the client target-selection rule against `map`.
#[must_use]
pub fn decide_target(
    map: &CompactContextMap,
    query: &ControlQuery,
    expected_scope: &ScopeKey,
    expected_revision: Option<u64>,
) -> TargetDecision {
    if &map.scope != expected_scope {
        return TargetDecision::RequestResync {
            reason: ResyncReason::ForeignScope,
            target_id: None,
        };
    }
    if expected_revision.is_some_and(|rev| map.revision != rev) {
        return TargetDecision::RequestResync {
            reason: ResyncReason::RevisionMismatch,
            target_id: None,
        };
    }
    if map.completeness == Completeness::Incomplete {
        let reasons = &map.omissions.incomplete_reasons;
        let waking = reasons.iter().any(|r| {
            matches!(
                r,
                SourceIncompleteReason::BrowserWebGapContent
                    | SourceIncompleteReason::BrowserWebGapActions
            )
        });
        if waking {
            return TargetDecision::RequestResync {
                reason: ResyncReason::BrowserTreeWaking,
                target_id: None,
            };
        }
        let transient = reasons.is_empty()
            || reasons.iter().any(|r| {
                matches!(
                    r,
                    SourceIncompleteReason::AxTimedOut
                        | SourceIncompleteReason::AxIncomplete
                        | SourceIncompleteReason::ObserverEventsLost
                        | SourceIncompleteReason::RepeatedHandle
                )
            });
        if transient {
            return TargetDecision::RequestResync {
                reason: ResyncReason::IncompleteObservation,
                target_id: None,
            };
        }
        // Permanent size, AX element/depth, or traversal caps will repeat on
        // reset with the same budget: escalate to a scoped image instead of
        // requesting an infinite reset loop (S4).
        return image_fallback(
            ImageFallbackReason::TruncatedSurface,
            fallback_surface_bounds(map, None),
        );
    }

    if query.label.is_none() && query.identifier.is_none() && query.ancestry_label.is_none() {
        if map.surface_signals.sparse_ax {
            return image_fallback(
                if map.surface_signals.canvas_or_image_nodes > 0 {
                    ImageFallbackReason::AxPoorCanvas
                } else {
                    ImageFallbackReason::SparseSurface
                },
                fallback_surface_bounds(map, None),
            );
        }
        return TargetDecision::StopForDisambiguation {
            candidates: Vec::new(),
            reason: DisambiguationReason::InsufficientQuery,
        };
    }

    let matches: Vec<&CompactControl> = map
        .controls
        .iter()
        .filter(|control| matches_query(control, query))
        .collect();

    if matches.is_empty() {
        if map.surface_signals.sparse_ax || map.surface_signals.canvas_or_image_nodes > 0 {
            return image_fallback(
                if map.surface_signals.canvas_or_image_nodes > 0 {
                    ImageFallbackReason::AxPoorCanvas
                } else {
                    ImageFallbackReason::SparseSurface
                },
                fallback_surface_bounds(map, None),
            );
        }
        if map.surface_signals.unlabeled_controls > 0 && map.surface_signals.labeled_controls == 0 {
            return image_fallback(
                ImageFallbackReason::UnlabeledControl,
                fallback_surface_bounds(map, None),
            );
        }
        if map.omissions.omitted_elements > 0 {
            // Budget omissions are deterministic for a fixed budget: escalate
            // to a scoped image rather than looping on reset (S4).
            return image_fallback(
                ImageFallbackReason::OmittedByBudget,
                fallback_surface_bounds(map, None),
            );
        }
        return TargetDecision::StopForDisambiguation {
            candidates: Vec::new(),
            reason: DisambiguationReason::NoExactMatch,
        };
    }

    if matches.len() > 1 {
        return TargetDecision::StopForDisambiguation {
            candidates: matches.iter().map(|c| c.id.clone()).collect(),
            reason: DisambiguationReason::EqualLabelsMultipleMatches,
        };
    }

    let control = matches[0];

    // Never prove exact label equality from a truncated label (S1).
    if query.label.is_some() && control.label_truncated {
        if query.identifier.is_none() && control.disambiguation.same_name_count > 1 {
            return TargetDecision::StopForDisambiguation {
                candidates: vec![control.id.clone()],
                reason: DisambiguationReason::AmbiguousWithOmittedSibling,
            };
        }
        if control.state.protected {
            return TargetDecision::StopForDisambiguation {
                candidates: vec![control.id.clone()],
                reason: DisambiguationReason::ProtectedContentRedacted,
            };
        }
        return TargetDecision::RequestDetail {
            id: control.id.clone(),
            revision: map.revision,
            query: ControlDetailQuery::Attributes {
                attributes: vec![DetailAttribute::Title, DetailAttribute::Description],
            },
            reason: DetailReason::TruncatedLabelOrValue,
        };
    }

    // Validate identifier uniqueness across ALL traversed controls (S1/S5).
    if query.identifier.is_some() {
        if control.disambiguation.identifier_truncated {
            return TargetDecision::StopForDisambiguation {
                candidates: vec![control.id.clone()],
                reason: DisambiguationReason::TruncatedDisambiguator,
            };
        }
        if control.disambiguation.same_identifier_count > 1 {
            return TargetDecision::StopForDisambiguation {
                candidates: vec![control.id.clone()],
                reason: DisambiguationReason::AmbiguousWithOmittedSibling,
            };
        }
    }

    // Validate ancestry/dialog uniqueness across ALL traversed controls (S1).
    if let Some(ancestry_label) = query.ancestry_label.as_deref() {
        let target = ancestry_label.trim();
        let matched_truncated_ancestry = control.ancestry.iter().any(|step| {
            step.label_truncated
                && step
                    .label
                    .as_deref()
                    .is_some_and(|label| label.trim() == target)
        }) || (control.dialog_truncated
            && control
                .dialog
                .as_deref()
                .is_some_and(|dialog| dialog.trim() == target));
        if matched_truncated_ancestry {
            return TargetDecision::StopForDisambiguation {
                candidates: vec![control.id.clone()],
                reason: DisambiguationReason::TruncatedDisambiguator,
            };
        }
        if query.identifier.is_none()
            && control
                .disambiguation
                .ambiguous_ancestry_labels
                .iter()
                .any(|amb| amb.trim() == target)
        {
            return TargetDecision::StopForDisambiguation {
                candidates: vec![control.id.clone()],
                reason: DisambiguationReason::AmbiguousWithOmittedSibling,
            };
        }
    }

    // Duplicate counts are scoped by role and label. If either is missing,
    // a pruned control can still match unless an identifier proves uniqueness.
    let omitted_match =
        map.omissions.omitted_elements > 0 && (query.role.is_none() || query.label.is_none());
    if query.identifier.is_none()
        && (omitted_match
            || (query.ancestry_label.is_none() && control.disambiguation.same_name_count > 1))
    {
        return TargetDecision::StopForDisambiguation {
            candidates: vec![control.id.clone()],
            reason: DisambiguationReason::AmbiguousWithOmittedSibling,
        };
    }

    // Untraversed nodes were never inspected, so uniqueness across the window
    // cannot be established without visual confirmation (S1/S4).
    if map.omissions.omitted_by_traversal_cap > 0 {
        return image_fallback(
            ImageFallbackReason::OmittedByBudget,
            fallback_surface_bounds(map, Some(control)),
        );
    }

    if control.state.enabled == Some(false) {
        return TargetDecision::StopForDisambiguation {
            candidates: vec![control.id.clone()],
            reason: DisambiguationReason::ControlDisabled,
        };
    }

    if control.label.is_none() && query.identifier.is_none() {
        return image_fallback(
            ImageFallbackReason::UnlabeledControl,
            control
                .bounds
                .or_else(|| fallback_surface_bounds(map, Some(control))),
        );
    }

    if query.require_onscreen {
        if control.state.offscreen {
            return image_fallback(
                ImageFallbackReason::OffscreenControl,
                fallback_surface_bounds(map, Some(control)),
            );
        }
        if control.state.clipped {
            return image_fallback(
                ImageFallbackReason::ClippedControl,
                control
                    .bounds
                    .or_else(|| fallback_surface_bounds(map, Some(control))),
            );
        }
    }

    if query.require_full_text {
        if control.state.protected {
            return TargetDecision::StopForDisambiguation {
                candidates: vec![control.id.clone()],
                reason: DisambiguationReason::ProtectedContentRedacted,
            };
        }
        if control.text.as_ref().is_some_and(|t| t.truncated) {
            return TargetDecision::RequestDetail {
                id: control.id.clone(),
                revision: map.revision,
                query: ControlDetailQuery::TextRange {
                    start_utf16: 0,
                    length_utf16: DEFAULT_DETAIL_MAX_RANGE_UTF16.min(1024),
                },
                reason: DetailReason::TruncatedText,
            };
        }
        if control.label_truncated || control.value_truncated {
            return TargetDecision::RequestDetail {
                id: control.id.clone(),
                revision: map.revision,
                query: ControlDetailQuery::Attributes {
                    attributes: vec![
                        DetailAttribute::Title,
                        DetailAttribute::Description,
                        DetailAttribute::Value,
                    ],
                },
                reason: DetailReason::TruncatedLabelOrValue,
            };
        }
    }

    // Never return UseControl for a cached, unrefreshed row from a partial
    // refresh pull: require a targeted refresh of this control first (S7).
    if map.omissions.partial_refresh_only
        && !map
            .refreshed_ids
            .as_ref()
            .is_some_and(|ids| ids.contains(&control.id))
    {
        return TargetDecision::RequestResync {
            reason: ResyncReason::TargetNotRefreshed,
            target_id: Some(control.id.clone()),
        };
    }

    TargetDecision::UseControl {
        id: control.id.clone(),
        display_index: control.display_index,
        revision: map.revision,
    }
}

/// Returns the containing dialog/popover surface bounds when `control` lives
/// inside an active dialog/popover, otherwise the window bounds (S3).
fn fallback_surface_bounds(
    map: &CompactContextMap,
    control: Option<&CompactControl>,
) -> Option<CompactBounds> {
    if let Some(ctrl) = control {
        // Check self + direct parent chain against `active_dialogs` first, then label.
        let mut cursor = Some(&ctrl.id);
        let mut hops = 0usize;
        while let Some(pid) = cursor {
            if hops >= 32 {
                break;
            }
            if let Some(overlay) = map
                .active_dialogs
                .iter()
                .chain(&map.active_menus)
                .find(|d| &d.id == pid)
                && overlay.bounds.is_some()
            {
                return overlay.bounds;
            }
            cursor = map
                .controls
                .iter()
                .find(|c| &c.id == pid)
                .and_then(|c| c.parent_id.as_ref());
            hops += 1;
        }
        if let Some(dialog_label) = ctrl.dialog.as_deref()
            && let Some(dialog) = map
                .active_dialogs
                .iter()
                .find(|d| d.label.as_deref().unwrap_or(&d.role) == dialog_label)
            && dialog.bounds.is_some()
        {
            return dialog.bounds;
        }
    }
    map.window_bounds
}

fn matches_query(control: &CompactControl, query: &ControlQuery) -> bool {
    if let Some(role) = &query.role
        && &control.role != role
    {
        return false;
    }
    if let Some(label) = &query.label {
        let Some(actual) = control.label.as_deref() else {
            return false;
        };
        if actual.trim() != label.trim() {
            return false;
        }
    }
    if let Some(ancestry_label) = &query.ancestry_label {
        let target = ancestry_label.trim();
        let in_ancestry = control
            .ancestry
            .iter()
            .any(|step| step.label.as_deref().is_some_and(|l| l.trim() == target));
        let in_dialog = control
            .dialog
            .as_deref()
            .is_some_and(|d| d.trim() == target);
        if !in_ancestry && !in_dialog {
            return false;
        }
    }
    if let Some(layer) = query.layer
        && control.layer != layer
    {
        return false;
    }
    if let Some(identifier) = &query.identifier
        && control.disambiguation.identifier.as_deref() != Some(identifier.as_str())
    {
        return false;
    }
    if let Some(action) = &query.required_action
        && !control.actions.iter().any(|a| a == action)
    {
        return false;
    }
    true
}

fn image_fallback(
    reason: ImageFallbackReason,
    crop_bounds: Option<CompactBounds>,
) -> TargetDecision {
    TargetDecision::RequestScopedImage {
        reason,
        crop_bounds,
        units: BOUNDS_UNITS.to_string(),
    }
}
