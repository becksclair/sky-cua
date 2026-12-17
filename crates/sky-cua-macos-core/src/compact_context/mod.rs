//! Bounded, read-only compact control maps, revisioned deltas, client
//! reconstruction, targeted detail queries, and target-choice rules.
//!
//! This module is pure and builds on every target so its unit, reconstruction,
//! negative-control, and offline choice benchmark tests run in any workspace
//! gate. On macOS, `compact` and `detail` in `sky-cua-ax` feed this
//! projection directly from `#166`'s real Accessibility revisions and retained
//! lane handles without minting any action authority.

#[cfg(test)]
pub mod benchmark;
pub mod decision;
pub mod delta;
pub mod project;

#[cfg(test)]
mod tests;

pub use decision::{
    ControlQuery, DetailReason, DisambiguationReason, ImageFallbackReason, ResyncReason,
    TargetDecision, decide_target,
};
pub use delta::{
    ApplyError, CompactContextClient, CompactContextProducer, ResolveError, diff_maps,
};
pub use project::project_snapshot;
pub use sky_cua_platform::model::compact_context::{
    AncestryStep, BOUNDS_UNITS, CompactBounds, CompactContextBudget, CompactContextDelta,
    CompactContextMap, CompactContextOmissions, CompactContextUpdate, CompactControl,
    CompactControlChange, CompactNumericMeta, CompactTextMeta, Completeness, ContextAuthority,
    ControlDetailPayload, ControlDetailQuery, ControlDetailResult, ControlLayer, ControlState,
    DEFAULT_DETAIL_MAX_BYTES, DEFAULT_DETAIL_MAX_RANGE_UTF16, DEFAULT_MAX_ANCESTRY_DEPTH,
    DEFAULT_MAX_DESCRIPTION_BYTES, DEFAULT_MAX_ELEMENTS, DEFAULT_MAX_LABEL_BYTES,
    DEFAULT_MAX_NEIGHBORS, DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_MAX_RETAINED_REVISIONS,
    DEFAULT_MAX_RETAINED_SESSIONS, DEFAULT_MAX_TEXT_PREVIEW_BYTES, DEFAULT_MAX_TRAVERSAL_NODES,
    DEFAULT_MAX_VALUE_BYTES, DetailAttribute, DialogSummary, DisambiguationMeta, ProjectionRequest,
    PruningMode, ScopeKey, ScopedControlId, SourceIncompleteReason, SourceNode, SourceSnapshot,
    SurfaceSignals, TEXT_RANGE_UNITS, ToggleState, UNTRUSTED_UI_DATA_NOTICE,
    truncate_utf8_with_content_utf16, truncate_utf8_with_ellipsis,
};

/// Text in the protected field of the `CompactContext` fixture. It must never
/// appear in a compact map.
#[cfg(any(test, feature = "test-support"))]
pub const PROTECTED_SENTINEL: &str = "SKY_SENTINEL_SECRET_174_DO_NOT_LEAK";
