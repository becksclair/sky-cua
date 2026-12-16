//! Revisioned incremental deltas, bounded producer retention, and atomic
//! client-side reconstruction with strict scope, revision, reference, and
//! completeness validation.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use super::project::{ProjectionRequest, project_snapshot};
use super::{
    BOUNDS_UNITS, CompactBounds, CompactContextBudget, CompactContextMap, CompactContextOmissions,
    CompactControl, Completeness, ContextAuthority, DialogSummary, ScopeKey, ScopedControlId,
    SourceSnapshot, SurfaceSignals, TEXT_RANGE_UNITS, UNTRUSTED_UI_DATA_NOTICE,
};

/// One revisioned context update emitted to an operator/client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompactContextUpdate {
    Reset(CompactContextMap),
    Delta(CompactContextDelta),
}

impl CompactContextUpdate {
    #[must_use]
    pub fn scope(&self) -> &ScopeKey {
        match self {
            Self::Reset(map) => &map.scope,
            Self::Delta(delta) => &delta.scope,
        }
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        match self {
            Self::Reset(map) => map.revision,
            Self::Delta(delta) => delta.revision,
        }
    }

    #[must_use]
    pub fn base_revision(&self) -> Option<u64> {
        match self {
            Self::Reset(map) => map.base_revision,
            Self::Delta(delta) => Some(delta.base_revision),
        }
    }

    #[must_use]
    pub fn completeness(&self) -> Completeness {
        match self {
            Self::Reset(map) => map.completeness,
            Self::Delta(delta) => delta.completeness,
        }
    }

    #[must_use]
    pub fn is_reset(&self) -> bool {
        matches!(self, Self::Reset(_))
    }
}

/// Incremental change set between an exact complete/bounded `base_revision`
/// and `revision` in the same [`ScopeKey`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactContextDelta {
    pub authority: ContextAuthority,
    pub untrusted_ui_data: bool,
    pub scope: ScopeKey,
    pub base_revision: u64,
    pub revision: u64,
    pub completeness: Completeness,
    pub omissions: CompactContextOmissions,
    pub surface_signals: SurfaceSignals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_bounds: Option<CompactBounds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_id: Option<ScopedControlId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<ScopedControlId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_dialogs: Vec<DialogSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed_ids: Option<Vec<ScopedControlId>>,
    pub changes: Vec<CompactControlChange>,
    /// Present only when control ordering changed (insert, delete, reparent, or
    /// sibling reorder). Avoids resending unchanged control payloads solely due
    /// to observation-local `display_index` shifts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_order: Option<Vec<ScopedControlId>>,
}

/// Typed operation within a [`CompactContextDelta`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CompactControlChange {
    Add { control: CompactControl },
    Update { control: CompactControl },
    Reparent { control: CompactControl },
    Delete { id: ScopedControlId },
}

/// Why [`CompactContextClient::apply`] refused an update without mutating state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    ScopeMismatch {
        expected: ScopeKey,
        actual: ScopeKey,
    },
    MissingBase,
    IncompleteBase,
    IncompleteRequiresReset,
    IncompleteDeltaCannotClaimComplete,
    RevisionMismatch {
        expected_base: u64,
        actual_base: u64,
    },
    StaleRevision {
        current: u64,
        incoming: u64,
    },
    ForeignControlId {
        id: ScopedControlId,
    },
    DuplicateControlId {
        id: ScopedControlId,
    },
    UnknownReference {
        id: ScopedControlId,
    },
    InvalidDisplayIndex {
        expected: usize,
        actual: usize,
    },
    DisplayOrderMismatch,
}

/// Why [`CompactContextClient::resolve`] refused a control reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    NoProjection,
    ForeignSession {
        expected: ScopeKey,
        actual: ScopeKey,
    },
    IncompleteProjection,
    StaleRevision {
        current: u64,
        requested: u64,
    },
    ForeignControlId {
        id: ScopedControlId,
    },
    UnknownControl {
        id: ScopedControlId,
    },
}

impl CompactContextMap {
    /// Checks exact structural equivalence between a reconstructed map and a
    /// freshly projected full map, including omissions, completeness,
    /// disambiguation, and observation-local display indices (ignoring only
    /// `base_revision`, which is `None` on a full reset and `Some(prev)` on a
    /// delta reconstruction).
    #[must_use]
    pub fn structurally_equivalent(&self, other: &Self) -> bool {
        self.authority == other.authority
            && self.untrusted_ui_data == other.untrusted_ui_data
            && self.data_notice == other.data_notice
            && self.scope == other.scope
            && self.revision == other.revision
            && self.completeness == other.completeness
            && self.bounds_units == other.bounds_units
            && self.text_range_units == other.text_range_units
            && self.window_title == other.window_title
            && self.window_bounds == other.window_bounds
            && self.focus_id == other.focus_id
            && self.target_id == other.target_id
            && self.active_dialogs == other.active_dialogs
            && self.omissions == other.omissions
            && self.surface_signals == other.surface_signals
            && self.refreshed_ids == other.refreshed_ids
            && self.controls == other.controls
    }
}

/// Bounded producer retaining recent projected maps per scope so it can emit
/// compact deltas on exact matching bases and force resets whenever continuity
/// or completeness breaks.
#[derive(Debug)]
pub struct CompactContextProducer {
    budget: CompactContextBudget,
    session_order: VecDeque<ScopeKey>,
    history: HashMap<ScopeKey, VecDeque<CompactContextMap>>,
}

impl Default for CompactContextProducer {
    fn default() -> Self {
        Self::new(CompactContextBudget::default())
    }
}

impl CompactContextProducer {
    #[must_use]
    pub fn new(budget: CompactContextBudget) -> Self {
        Self {
            budget,
            session_order: VecDeque::new(),
            history: HashMap::new(),
        }
    }

    #[must_use]
    pub fn budget(&self) -> &CompactContextBudget {
        &self.budget
    }

    #[must_use]
    pub fn retained_sessions(&self) -> usize {
        self.history.len()
    }

    #[must_use]
    pub fn retained_revisions(&self, scope: &ScopeKey) -> usize {
        self.history.get(scope).map_or(0, VecDeque::len)
    }

    /// Produces either a bounded [`CompactContextUpdate::Delta`] from the exact
    /// retained `base_revision` or a full [`CompactContextUpdate::Reset`].
    pub fn emit(
        &mut self,
        snapshot: &SourceSnapshot,
        request: &ProjectionRequest,
    ) -> CompactContextUpdate {
        let mut full = project_snapshot(snapshot, request, &self.budget);

        let update = match self.try_build_delta(snapshot, &full) {
            Some(delta) => CompactContextUpdate::Delta(delta),
            None => {
                full.base_revision = None;
                CompactContextUpdate::Reset(full.clone())
            }
        };

        self.retain(full);
        update
    }

    /// Evicts retained history for one scope (e.g. window closed or session ended).
    pub fn clear_scope(&mut self, scope: &ScopeKey) {
        self.history.remove(scope);
        self.session_order.retain(|existing| existing != scope);
    }

    fn try_build_delta(
        &self,
        snapshot: &SourceSnapshot,
        next: &CompactContextMap,
    ) -> Option<CompactContextDelta> {
        if snapshot.partial
            || next.completeness == Completeness::Incomplete
            || next.omissions.source_partial
            || next.omissions.response_truncated
        {
            return None;
        }
        let base_rev = snapshot.base_revision?;
        if next.revision <= base_rev {
            return None;
        }
        let prev = self
            .history
            .get(&snapshot.scope)?
            .iter()
            .rev()
            .find(|map| map.revision == base_rev)?;
        if prev.completeness == Completeness::Incomplete || prev.omissions.source_partial {
            return None;
        }

        let delta = diff_maps(prev, next);
        // Ensure a delta never exceeds the response byte budget or costs more
        // than sending a full Reset.
        let delta_bytes = serde_json::to_string(&CompactContextUpdate::Delta(delta.clone()))
            .ok()?
            .len();
        if delta_bytes > self.budget.max_response_bytes {
            return None;
        }
        let mut reset_preview = next.clone();
        reset_preview.base_revision = None;
        let reset_bytes = serde_json::to_string(&CompactContextUpdate::Reset(reset_preview))
            .ok()?
            .len();
        if delta_bytes >= reset_bytes {
            return None;
        }
        Some(delta)
    }

    fn retain(&mut self, map: CompactContextMap) {
        let scope = map.scope.clone();
        if map.completeness == Completeness::Incomplete {
            // An incomplete observation can never serve as a delta base.
            self.clear_scope(&scope);
            return;
        }

        let max_revs = self.budget.max_retained_revisions.max(1);
        let max_sessions = self.budget.max_retained_sessions.max(1);

        if !self.history.contains_key(&scope) {
            while self.history.len() >= max_sessions {
                if let Some(oldest) = self.session_order.pop_front() {
                    self.history.remove(&oldest);
                } else {
                    break;
                }
            }
            self.session_order.push_back(scope.clone());
        } else {
            self.session_order.retain(|existing| existing != &scope);
            self.session_order.push_back(scope.clone());
        }

        let ring = self.history.entry(scope).or_default();
        ring.push_back(map);
        while ring.len() > max_revs {
            ring.pop_front();
        }
    }
}

/// Diffs two validated maps in the same scope into a [`CompactContextDelta`].
#[must_use]
pub fn diff_maps(prev: &CompactContextMap, next: &CompactContextMap) -> CompactContextDelta {
    let mut prev_by_id: HashMap<&ScopedControlId, &CompactControl> =
        prev.controls.iter().map(|c| (&c.id, c)).collect();
    let mut changes: Vec<CompactControlChange> = Vec::new();

    for control in &next.controls {
        match prev_by_id.remove(&control.id) {
            None => changes.push(CompactControlChange::Add {
                control: control.clone(),
            }),
            Some(old) if old.parent_id != control.parent_id => {
                changes.push(CompactControlChange::Reparent {
                    control: control.clone(),
                });
            }
            Some(old) if !same_control_ignoring_display_index(old, control) => {
                changes.push(CompactControlChange::Update {
                    control: control.clone(),
                });
            }
            Some(_) => {}
        }
    }

    for old in &prev.controls {
        if prev_by_id.contains_key(&old.id) {
            changes.push(CompactControlChange::Delete { id: old.id.clone() });
        }
    }

    let order_changed = prev.controls.len() != next.controls.len()
        || prev
            .controls
            .iter()
            .zip(&next.controls)
            .any(|(a, b)| a.id != b.id);
    let display_order = order_changed.then(|| {
        next.controls
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>()
    });

    CompactContextDelta {
        authority: next.authority,
        untrusted_ui_data: next.untrusted_ui_data,
        scope: next.scope.clone(),
        base_revision: prev.revision,
        revision: next.revision,
        completeness: next.completeness,
        omissions: next.omissions.clone(),
        surface_signals: next.surface_signals.clone(),
        window_title: next.window_title.clone(),
        window_bounds: next.window_bounds,
        focus_id: next.focus_id.clone(),
        target_id: next.target_id.clone(),
        active_dialogs: next.active_dialogs.clone(),
        refreshed_ids: next.refreshed_ids.clone(),
        changes,
        display_order,
    }
}

fn same_control_ignoring_display_index(a: &CompactControl, b: &CompactControl) -> bool {
    a.id == b.id
        && a.parent_id == b.parent_id
        && a.role == b.role
        && a.label == b.label
        && a.label_truncated == b.label_truncated
        && a.ancestry == b.ancestry
        && a.dialog == b.dialog
        && a.dialog_truncated == b.dialog_truncated
        && a.state == b.state
        && a.actions == b.actions
        && a.bounds == b.bounds
        && a.value == b.value
        && a.value_truncated == b.value_truncated
        && a.text == b.text
        && a.numeric == b.numeric
        && a.disambiguation == b.disambiguation
        && a.detail_available == b.detail_available
}

/// Client-side state machine reconstructing full [`CompactContextMap`] state
/// from [`CompactContextUpdate`] messages.
#[derive(Debug, Clone)]
pub struct CompactContextClient {
    scope: ScopeKey,
    current: Option<CompactContextMap>,
}

impl CompactContextClient {
    #[must_use]
    pub fn new(scope: ScopeKey) -> Self {
        Self {
            scope,
            current: None,
        }
    }

    #[must_use]
    pub fn scope(&self) -> &ScopeKey {
        &self.scope
    }

    /// Explicitly switches the client to a new scope and discards all prior state.
    pub fn reset_scope(&mut self, scope: ScopeKey) {
        self.scope = scope;
        self.current = None;
    }

    #[must_use]
    pub fn current(&self) -> Option<&CompactContextMap> {
        self.current.as_ref()
    }

    /// Returns the revision usable as the next delta `base`, or `None` if there
    /// is no projection or the current projection is [`Completeness::Incomplete`].
    #[must_use]
    pub fn base_revision(&self) -> Option<u64> {
        self.current
            .as_ref()
            .filter(|map| map.completeness != Completeness::Incomplete)
            .map(|map| map.revision)
    }

    /// Atomically applies a reset or incremental delta. On any error, leaves
    /// `self.current` unchanged so the caller can safely request a full reset.
    pub fn apply(&mut self, update: &CompactContextUpdate) -> Result<(), ApplyError> {
        match update {
            CompactContextUpdate::Reset(map) => self.apply_reset(map),
            CompactContextUpdate::Delta(delta) => self.apply_delta(delta),
        }
    }

    /// Resolves a scoped control ID against the exact scope and current
    /// complete/bounded revision. Rejects foreign sessions, stale revisions,
    /// incomplete projections, and deleted/replaced IDs.
    pub fn resolve(
        &self,
        scope: &ScopeKey,
        revision: u64,
        id: &ScopedControlId,
    ) -> Result<&CompactControl, ResolveError> {
        if scope != &self.scope {
            return Err(ResolveError::ForeignSession {
                expected: self.scope.clone(),
                actual: scope.clone(),
            });
        }
        let map = self.current.as_ref().ok_or(ResolveError::NoProjection)?;
        if map.completeness == Completeness::Incomplete {
            return Err(ResolveError::IncompleteProjection);
        }
        if map.revision != revision {
            return Err(ResolveError::StaleRevision {
                current: map.revision,
                requested: revision,
            });
        }
        if !id.belongs_to(&self.scope) {
            return Err(ResolveError::ForeignControlId { id: id.clone() });
        }
        map.controls
            .iter()
            .find(|c| &c.id == id)
            .ok_or_else(|| ResolveError::UnknownControl { id: id.clone() })
    }

    fn apply_reset(&mut self, map: &CompactContextMap) -> Result<(), ApplyError> {
        if map.scope != self.scope {
            return Err(ApplyError::ScopeMismatch {
                expected: self.scope.clone(),
                actual: map.scope.clone(),
            });
        }
        if let Some(existing) = &self.current
            && map.revision <= existing.revision
        {
            return Err(ApplyError::StaleRevision {
                current: existing.revision,
                incoming: map.revision,
            });
        }
        validate_map_integrity(map)?;
        self.current = Some(map.clone());
        Ok(())
    }

    fn apply_delta(&mut self, delta: &CompactContextDelta) -> Result<(), ApplyError> {
        if delta.scope != self.scope {
            return Err(ApplyError::ScopeMismatch {
                expected: self.scope.clone(),
                actual: delta.scope.clone(),
            });
        }
        let base = self.current.as_ref().ok_or(ApplyError::MissingBase)?;
        if base.completeness == Completeness::Incomplete {
            return Err(ApplyError::IncompleteBase);
        }
        if delta.completeness == Completeness::Incomplete
            || delta.omissions.source_partial
            || delta.omissions.response_truncated
        {
            return Err(ApplyError::IncompleteRequiresReset);
        }
        if delta.completeness == Completeness::Complete && delta.omissions.has_any_omission() {
            return Err(ApplyError::IncompleteDeltaCannotClaimComplete);
        }
        if delta.revision <= base.revision {
            return Err(ApplyError::StaleRevision {
                current: base.revision,
                incoming: delta.revision,
            });
        }
        if delta.base_revision != base.revision {
            return Err(ApplyError::RevisionMismatch {
                expected_base: base.revision,
                actual_base: delta.base_revision,
            });
        }

        let mut rows: HashMap<ScopedControlId, CompactControl> = base
            .controls
            .iter()
            .map(|c| (c.id.clone(), c.clone()))
            .collect();

        for change in &delta.changes {
            match change {
                CompactControlChange::Add { control } => {
                    if !control.id.belongs_to(&self.scope) {
                        return Err(ApplyError::ForeignControlId {
                            id: control.id.clone(),
                        });
                    }
                    if rows.contains_key(&control.id) {
                        return Err(ApplyError::DuplicateControlId {
                            id: control.id.clone(),
                        });
                    }
                    rows.insert(control.id.clone(), control.clone());
                }
                CompactControlChange::Update { control }
                | CompactControlChange::Reparent { control } => {
                    if !control.id.belongs_to(&self.scope) {
                        return Err(ApplyError::ForeignControlId {
                            id: control.id.clone(),
                        });
                    }
                    if !rows.contains_key(&control.id) {
                        return Err(ApplyError::UnknownReference {
                            id: control.id.clone(),
                        });
                    }
                    rows.insert(control.id.clone(), control.clone());
                }
                CompactControlChange::Delete { id } => {
                    if !id.belongs_to(&self.scope) {
                        return Err(ApplyError::ForeignControlId { id: id.clone() });
                    }
                    if rows.remove(id).is_none() {
                        return Err(ApplyError::UnknownReference { id: id.clone() });
                    }
                }
            }
        }

        let ordered_ids: Vec<ScopedControlId> = match &delta.display_order {
            Some(ids) => {
                if ids.len() != rows.len() {
                    return Err(ApplyError::DisplayOrderMismatch);
                }
                let mut seen = HashSet::with_capacity(ids.len());
                for id in ids {
                    if !id.belongs_to(&self.scope) {
                        return Err(ApplyError::ForeignControlId { id: id.clone() });
                    }
                    if !seen.insert(id) {
                        return Err(ApplyError::DuplicateControlId { id: id.clone() });
                    }
                    if !rows.contains_key(id) {
                        return Err(ApplyError::UnknownReference { id: id.clone() });
                    }
                }
                ids.clone()
            }
            None => {
                let ids: Vec<ScopedControlId> =
                    base.controls.iter().map(|c| c.id.clone()).collect();
                if ids.len() != rows.len() || ids.iter().any(|id| !rows.contains_key(id)) {
                    return Err(ApplyError::DisplayOrderMismatch);
                }
                ids
            }
        };

        let mut controls = Vec::with_capacity(ordered_ids.len());
        for (display_index, id) in ordered_ids.into_iter().enumerate() {
            let mut control = rows
                .remove(&id)
                .ok_or_else(|| ApplyError::UnknownReference { id: id.clone() })?;
            control.display_index = display_index;
            controls.push(control);
        }

        let candidate = CompactContextMap {
            authority: delta.authority,
            untrusted_ui_data: delta.untrusted_ui_data,
            data_notice: UNTRUSTED_UI_DATA_NOTICE.to_string(),
            scope: delta.scope.clone(),
            base_revision: Some(delta.base_revision),
            revision: delta.revision,
            completeness: delta.completeness,
            bounds_units: BOUNDS_UNITS.to_string(),
            text_range_units: TEXT_RANGE_UNITS.to_string(),
            window_title: delta.window_title.clone(),
            window_bounds: delta.window_bounds,
            focus_id: delta.focus_id.clone(),
            target_id: delta.target_id.clone(),
            active_dialogs: delta.active_dialogs.clone(),
            omissions: delta.omissions.clone(),
            surface_signals: delta.surface_signals.clone(),
            refreshed_ids: delta.refreshed_ids.clone(),
            controls,
        };
        validate_map_integrity(&candidate)?;
        self.current = Some(candidate);
        Ok(())
    }
}

fn validate_map_integrity(map: &CompactContextMap) -> Result<(), ApplyError> {
    if map.completeness == Completeness::Complete && map.omissions.has_any_omission() {
        return Err(ApplyError::IncompleteDeltaCannotClaimComplete);
    }
    if (map.omissions.source_partial || map.omissions.response_truncated)
        && map.completeness != Completeness::Incomplete
    {
        return Err(ApplyError::IncompleteDeltaCannotClaimComplete);
    }

    let mut ids = HashSet::with_capacity(map.controls.len());
    for (idx, control) in map.controls.iter().enumerate() {
        if !control.id.belongs_to(&map.scope) {
            return Err(ApplyError::ForeignControlId {
                id: control.id.clone(),
            });
        }
        if !ids.insert(&control.id) {
            return Err(ApplyError::DuplicateControlId {
                id: control.id.clone(),
            });
        }
        if control.display_index != idx {
            return Err(ApplyError::InvalidDisplayIndex {
                expected: idx,
                actual: control.display_index,
            });
        }
    }

    for control in &map.controls {
        if let Some(parent) = &control.parent_id {
            if !parent.belongs_to(&map.scope) {
                return Err(ApplyError::ForeignControlId { id: parent.clone() });
            }
            if !ids.contains(parent) {
                return Err(ApplyError::UnknownReference { id: parent.clone() });
            }
        }
    }

    if let Some(focus) = &map.focus_id
        && !ids.contains(focus)
    {
        return Err(ApplyError::UnknownReference { id: focus.clone() });
    }
    if let Some(target) = &map.target_id
        && !ids.contains(target)
    {
        return Err(ApplyError::UnknownReference { id: target.clone() });
    }
    for dialog in &map.active_dialogs {
        if !ids.contains(&dialog.id) {
            return Err(ApplyError::UnknownReference {
                id: dialog.id.clone(),
            });
        }
    }
    if let Some(refreshed) = &map.refreshed_ids {
        for id in refreshed {
            if !id.belongs_to(&map.scope) {
                return Err(ApplyError::ForeignControlId { id: id.clone() });
            }
        }
    }
    Ok(())
}
