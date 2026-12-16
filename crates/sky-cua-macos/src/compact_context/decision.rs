//! Deterministic client decision rule over a compact control map.
//!
//! Prefers a unique, current, visible semantic control. Requests a narrow
//! detail read or fresh scoped image for sparse, clipped, canvas, unlabeled,
//! ambiguous, or stale content. Stops for disambiguation when no unique target
//! is provable. Never substitutes a similar label or a prior coordinate.

use serde::{Deserialize, Serialize};

use super::{
    BOUNDS_UNITS, CompactBounds, CompactContextMap, CompactControl, Completeness,
    ControlDetailQuery, DEFAULT_DETAIL_MAX_RANGE_UTF16, DetailAttribute, ScopeKey, ScopedControlId,
    SourceIncompleteReason,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    ForeignScope,
    RevisionMismatch,
    IncompleteObservation,
    BrowserTreeWaking,
    OmittedByBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisambiguationReason {
    EqualLabelsMultipleMatches,
    AmbiguousWithOmittedSibling,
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
    /// Semantic context is sparse, canvas-only, unlabeled, clipped, or off-screen:
    /// request a fresh scoped image (with optional crop bounds in desktop points).
    RequestScopedImage {
        reason: ImageFallbackReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        crop_bounds: Option<CompactBounds>,
        units: String,
    },
    /// Context is stale, foreign, waking, incomplete, or budget-omitted:
    /// resync via full reset before choosing.
    RequestResync { reason: ResyncReason },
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
        };
    }
    if expected_revision.is_some_and(|rev| map.revision != rev) {
        return TargetDecision::RequestResync {
            reason: ResyncReason::RevisionMismatch,
        };
    }
    if map.completeness == Completeness::Incomplete {
        let waking = map.omissions.incomplete_reasons.iter().any(|r| {
            matches!(
                r,
                SourceIncompleteReason::BrowserWebGapContent
                    | SourceIncompleteReason::BrowserWebGapActions
            )
        });
        return TargetDecision::RequestResync {
            reason: if waking {
                ResyncReason::BrowserTreeWaking
            } else {
                ResyncReason::IncompleteObservation
            },
        };
    }

    if query.label.is_none() && query.identifier.is_none() && query.ancestry_label.is_none() {
        if map.surface_signals.sparse_ax {
            return image_fallback(
                if map.surface_signals.canvas_or_image_nodes > 0 {
                    ImageFallbackReason::AxPoorCanvas
                } else {
                    ImageFallbackReason::SparseSurface
                },
                map.window_bounds,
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
                map.window_bounds,
            );
        }
        if map.surface_signals.unlabeled_controls > 0 && map.surface_signals.labeled_controls == 0 {
            return image_fallback(ImageFallbackReason::UnlabeledControl, map.window_bounds);
        }
        if map.omissions.omitted_elements > 0 {
            return TargetDecision::RequestResync {
                reason: ResyncReason::OmittedByBudget,
            };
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
    let has_disambiguator = query.ancestry_label.is_some() || query.identifier.is_some();
    if control.disambiguation.same_name_count > 1 && !has_disambiguator {
        return TargetDecision::StopForDisambiguation {
            candidates: vec![control.id.clone()],
            reason: DisambiguationReason::AmbiguousWithOmittedSibling,
        };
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
            control.bounds.or(map.window_bounds),
        );
    }

    if query.require_onscreen {
        if control.state.offscreen {
            return image_fallback(ImageFallbackReason::OffscreenControl, map.window_bounds);
        }
        if control.state.clipped {
            return image_fallback(
                ImageFallbackReason::ClippedControl,
                control.bounds.or(map.window_bounds),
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

    TargetDecision::UseControl {
        id: control.id.clone(),
        display_index: control.display_index,
        revision: map.revision,
    }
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
