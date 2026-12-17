//! Production macOS bridge connecting `#166`'s live AX revisions and retained
//! lane handles to `crate::compact_context`.
//!
//! Strictly read-only: never publishes an AppShot, never touches `RefStore` or
//! `observations`, and never grants action authority.

use std::time::Duration;

use sky_cua_platform::diagnostics::BackendError;

use super::revision::{Delta, Identity, Projection, WalkMeta};
use super::{AxRuntime, TreeBudget, WebGap};
use crate::compact_context::{
    CompactContextBudget, CompactContextProducer, CompactContextUpdate, ProjectionRequest,
    ScopeKey, SourceIncompleteReason, SourceNode, SourceSnapshot,
};

/// Result of one live compact accessibility pull on macOS.
#[derive(Debug, Clone)]
pub struct CompactContextPull {
    pub update: CompactContextUpdate,
    pub ax_round_trips: usize,
    pub dirty_to_readable: Option<Duration>,
    pub unsupported_notifications: Vec<&'static str>,
}

/// Stateful per-window read-only session combining `#166`'s raw AX `Projection`
/// with `CompactContextProducer`.
pub struct CompactAccessibilitySession {
    raw: Projection,
    last_scope: Option<ScopeKey>,
    producer: CompactContextProducer,
}

impl Default for CompactAccessibilitySession {
    fn default() -> Self {
        Self::new(CompactContextBudget::default())
    }
}

impl CompactAccessibilitySession {
    #[must_use]
    pub fn new(budget: CompactContextBudget) -> Self {
        Self {
            raw: Projection::default(),
            last_scope: None,
            producer: CompactContextProducer::new(budget),
        }
    }

    #[must_use]
    pub fn budget(&self) -> &CompactContextBudget {
        self.producer.budget()
    }

    #[must_use]
    pub fn scope(&self) -> Option<&ScopeKey> {
        self.last_scope.as_ref()
    }

    #[must_use]
    pub fn revision(&self) -> Option<u64> {
        self.raw.revision().map(super::revision::Revision::raw)
    }

    /// Resets local session state, forcing the next pull to start with a full
    /// `#166` walk and emit a `CompactContextUpdate::Reset`.
    pub fn reset(&mut self) {
        if let Some(scope) = self.last_scope.take() {
            self.producer.clear_scope(&scope);
        }
        self.raw = Projection::default();
    }

    /// Pulls a revisioned compact update for `(pid, window_id)` using `#166`'s
    /// live AX tracker without evicting action handles or observations.
    pub async fn pull_on_runtime(
        &mut self,
        ax: &AxRuntime,
        pid: i32,
        window_id: u32,
        request: &ProjectionRequest,
        tree_budget: TreeBudget,
    ) -> Result<CompactContextPull, BackendError> {
        let same_window = self
            .last_scope
            .as_ref()
            .is_some_and(|s| s.pid == pid && s.window_id == window_id);
        let base = if same_window {
            self.raw.revision()
        } else {
            self.reset();
            None
        };
        let target = request
            .target_id
            .filter(|_| base.is_some())
            .map(Identity::from_raw);

        let (mut delta, mut meta) = ax
            .changes_with_meta(pid, window_id, base, target, tree_budget)
            .await?;

        let scope = ScopeKey::new(meta.session_id.clone(), pid, window_id);
        if self.last_scope.as_ref() != Some(&scope) {
            self.reset();
            self.last_scope = Some(scope.clone());
        }

        if !self.raw.apply(&delta) {
            // Lost continuity (e.g. out-of-order or stale base): force a fresh
            // full walk with no base rather than accepting a broken delta.
            self.reset();
            let (fresh_delta, fresh_meta) = ax
                .changes_with_meta(pid, window_id, None, None, tree_budget)
                .await?;
            let fresh_scope = ScopeKey::new(fresh_meta.session_id.clone(), pid, window_id);
            self.last_scope = Some(fresh_scope);
            assert!(
                self.raw.apply(&fresh_delta),
                "fresh reset delta must apply to empty projection"
            );
            delta = fresh_delta;
            meta = fresh_meta;
        }

        let current_scope = ScopeKey::new(meta.session_id.clone(), pid, window_id);
        let snapshot = source_snapshot_from_projection(&current_scope, &self.raw, &delta, &meta);
        let update = self.producer.emit(&snapshot, request);

        Ok(CompactContextPull {
            update,
            ax_round_trips: delta.round_trips,
            dirty_to_readable: delta.dirty_to_readable,
            unsupported_notifications: delta.unsupported,
        })
    }
}

pub(crate) fn source_snapshot_from_projection(
    scope: &ScopeKey,
    projection: &Projection,
    delta: &Delta,
    meta: &WalkMeta,
) -> SourceSnapshot {
    let mut reasons = Vec::new();
    if meta.truncated {
        reasons.push(SourceIncompleteReason::AxTruncated);
    }
    if meta.timed_out {
        reasons.push(SourceIncompleteReason::AxTimedOut);
    }
    if meta.incomplete {
        reasons.push(SourceIncompleteReason::AxIncomplete);
    }
    match meta.web_gap {
        Some(WebGap::Content) => reasons.push(SourceIncompleteReason::BrowserWebGapContent),
        Some(WebGap::Actions) => reasons.push(SourceIncompleteReason::BrowserWebGapActions),
        None => {}
    }
    if meta.repeated_root {
        reasons.push(SourceIncompleteReason::RepeatedHandle);
    }
    if meta.observer_lost {
        reasons.push(SourceIncompleteReason::ObserverEventsLost);
    }

    let nodes = projection
        .nodes()
        .iter()
        .map(|node| SourceNode {
            id: node.id.raw(),
            parent_id: node.parent.map(Identity::raw),
            data: node.data.clone(),
        })
        .collect();

    SourceSnapshot {
        scope: scope.clone(),
        base_revision: delta.base.map(|r| r.raw()),
        revision: delta.next.raw(),
        window_title: meta.window_title.clone(),
        window_bounds: Some(meta.window_bounds.clone()),
        nodes,
        partial: delta.partial || projection.is_partial(),
        incomplete_reasons: reasons,
        refreshed_ids: delta
            .refreshed
            .as_ref()
            .map(|ids| ids.iter().map(|id| id.raw()).collect()),
        ax_round_trips: delta.round_trips,
    }
}
