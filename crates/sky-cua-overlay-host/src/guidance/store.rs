//! Bounded guidance mark store with scoped session/generation/target/screen
//! ownership, cross-session isolation, rate limiting, presentation-time
//! validation, and first-paint/clear latency tracking.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::Instant;

use sky_cua_platform::model::{
    DiagnosticEntry, GUIDANCE_DEFAULT_TTL_MS, GUIDANCE_MAX_ID_BYTES, GUIDANCE_MAX_MARKS,
    GUIDANCE_MAX_PAINT_COST_UNITS, GUIDANCE_MAX_PENDING_DECISION_TTL_MS,
    GUIDANCE_MAX_STROKE_POINTS, GUIDANCE_MAX_TOTAL_MEMORY_BYTES, GUIDANCE_MAX_TTL_MS,
    GUIDANCE_MAX_UPDATES_PER_SEC, GUIDANCE_MIN_TTL_MS, GuidanceAnchor, GuidanceAuthority,
    GuidanceCapabilities, GuidanceClearReason, GuidanceCommand, GuidanceCounters,
    GuidanceInvalidationEvent, GuidanceMarkGeometry, GuidanceMarkKindTag, GuidanceMarkSpec,
    GuidanceMarkSummary, GuidanceRect, GuidanceStatus, GuidanceTargetObservation, GuidanceTone,
    PendingDecisionOutcome, Point2, sanitize_inert_label_text,
};

use crate::diagnostic;

const RATE_WINDOW_MS: u64 = 1_000;
const MIN_POINT_RADIUS_PX: f32 = 2.0;
const MAX_POINT_RADIUS_PX: f32 = 64.0;
const DEFAULT_POINT_RADIUS_PX: f32 = 7.0;
const MIN_HALO_RADIUS_PX: f32 = 4.0;
const MAX_HALO_RADIUS_PX: f32 = 240.0;
const MAX_CORNER_RADIUS_PX: f32 = 48.0;
const MIN_STROKE_WIDTH_PX: f32 = 1.0;
const MAX_STROKE_WIDTH_PX: f32 = 24.0;
const DEFAULT_STROKE_WIDTH_PX: f32 = 3.5;

/// One display available for presentation-time screen validation and output-local anchoring.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenDescriptor {
    pub screen_id: String,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
}

/// Live window-server state observed for a window target at presentation time.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetLiveState {
    pub present_on_screen: bool,
    pub on_active_space: bool,
    pub owner_pid: Option<u32>,
    pub bounds: Option<GuidanceRect>,
    pub screen_id: Option<String>,
    pub ambiguous: bool,
}

/// Platform and compositor facts supplied at presentation time.
#[derive(Debug, Clone, Default)]
pub struct PresentationEnv {
    pub capture_exclusion_proven: bool,
    pub safe_capture_barrier: bool,
    pub screen_locked: bool,
    pub screens: Vec<ScreenDescriptor>,
    /// Live window observations queried from the window server (keyed by window_id).
    pub live_targets: HashMap<String, TargetLiveState>,
}

/// Resolved mark geometry in desktop-logical coordinates (top-left origin).
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedMarkGeometry {
    Point {
        position: Point2,
        radius_px: f32,
    },
    Halo {
        center: Point2,
        radius_px: f32,
    },
    Rectangle {
        bounds: GuidanceRect,
        corner_radius_px: f32,
    },
    Arrow {
        from: Point2,
        to: Point2,
    },
    Label {
        position: Point2,
        text: String,
    },
    InkStroke {
        points: Vec<Point2>,
        width_px: f32,
    },
    PendingDecision {
        bounds: GuidanceRect,
        decision_id: String,
        action_hint: Option<String>,
    },
}

/// One validated, presentation-ready mark for the current frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGuidanceMark {
    pub id: String,
    pub session_id: String,
    pub kind: GuidanceMarkKindTag,
    pub tone: GuidanceTone,
    pub reduced_motion: bool,
    pub geometry: ResolvedMarkGeometry,
    pub screen_id: Option<String>,
    pub window_id: Option<String>,
    pub paint_cost_units: u32,
}

/// Output of presentation-time validation for one frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedGuidanceFrame {
    pub marks: Vec<ResolvedGuidanceMark>,
    pub animating: bool,
    pub total_paint_cost: u32,
    /// When all visible marks share a single window target, stack above it.
    pub stacking_window_id: Option<String>,
    pub revision: u64,
}

impl ResolvedGuidanceFrame {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }
}

/// Result of applying a single [`GuidanceCommand`].
#[derive(Debug, Clone)]
pub struct GuidanceApplyOutcome {
    pub ok: bool,
    pub changed: bool,
    pub diagnostics: Vec<DiagnosticEntry>,
}

#[derive(Debug, Clone)]
struct StoredMark {
    spec: GuidanceMarkSpec,
    created_at: Instant,
    expires_at_ms: u64,
    first_paint_us: Option<u64>,
    memory_bytes: usize,
    paint_cost_units: u32,
    initial_target_bounds: Option<GuidanceRect>,
    visible: bool,
    hidden_reason: Option<GuidanceClearReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TargetKey {
    window_id: String,
    control_id: Option<String>,
}

#[derive(Debug, Default)]
pub struct GuidanceStore {
    marks: BTreeMap<String, StoredMark>,
    session_generations: HashMap<String, u64>,
    session_update_timestamps: HashMap<String, VecDeque<u64>>,
    observations: HashMap<TargetKey, GuidanceTargetObservation>,
    reduced_motion: bool,
    capture_hidden: bool,
    screen_locked: bool,
    permission_lost: bool,
    revision: u64,
    last_presented_revision: u64,
    pending_clear_started: Option<Instant>,
    last_first_paint_us: Option<u64>,
    last_pending_decision_first_paint_us: Option<u64>,
    last_clear_us: Option<u64>,
    counters: GuidanceCounters,
}

impl GuidanceStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn capabilities(
        &self,
        visible_overlay: bool,
        capture_exclusion_proven: bool,
        safe_capture_barrier: bool,
    ) -> GuidanceCapabilities {
        GuidanceCapabilities {
            supported: visible_overlay,
            guide_only_no_input: true,
            capture_exclusion_proven,
            safe_capture_barrier,
            reduced_motion: self.reduced_motion,
            max_marks: GUIDANCE_MAX_MARKS as u32,
            max_text_bytes: sky_cua_platform::model::GUIDANCE_MAX_TEXT_BYTES as u32,
            max_stroke_points: GUIDANCE_MAX_STROKE_POINTS as u32,
            max_memory_bytes: GUIDANCE_MAX_TOTAL_MEMORY_BYTES as u32,
            max_ttl_ms: GUIDANCE_MAX_TTL_MS,
            max_updates_per_sec: GUIDANCE_MAX_UPDATES_PER_SEC,
            max_paint_cost_units: GUIDANCE_MAX_PAINT_COST_UNITS,
            supported_mark_kinds: GuidanceMarkKindTag::ALL.to_vec(),
        }
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn needs_present(&self) -> bool {
        self.revision != self.last_presented_revision
    }

    #[must_use]
    pub fn has_marks(&self) -> bool {
        !self.marks.is_empty()
    }

    /// Distinct window IDs referenced by active marks, for targeted presentation queries.
    #[must_use]
    pub fn referenced_window_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for mark in self.marks.values() {
            if let Some(wid) = mark.spec.scope.target.window_id.as_deref()
                && !ids.iter().any(|existing: &String| existing == wid)
            {
                ids.push(wid.to_string());
            }
        }
        ids
    }

    /// If every active mark targets the same window, returns that window ID so
    /// the host can stack its panels directly above it.
    #[must_use]
    pub fn unique_target_window_id(&self) -> Option<String> {
        if self.marks.is_empty()
            || self.capture_hidden
            || self.screen_locked
            || self.permission_lost
        {
            return None;
        }
        let mut unique: Option<Option<&str>> = None;
        for mark in self.marks.values() {
            let wid = mark.spec.scope.target.window_id.as_deref();
            unique = match unique {
                None => Some(wid),
                Some(existing) if existing == wid => Some(existing),
                Some(_) => return None,
            };
        }
        unique.flatten().map(str::to_string)
    }

    #[must_use]
    pub fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    #[must_use]
    pub fn capture_hidden(&self) -> bool {
        self.capture_hidden
    }

    pub fn set_capture_hidden(&mut self, hidden: bool, now: Instant) {
        if self.capture_hidden == hidden {
            return;
        }
        self.capture_hidden = hidden;
        if hidden {
            self.pending_clear_started = Some(now);
        }
        self.bump_revision();
    }

    #[must_use]
    pub fn status(&self) -> GuidanceStatus {
        let mut visible_mark_count = 0_u32;
        let mut hidden_mark_count = 0_u32;
        let mut pending_decision_count = 0_u32;
        let mut paint_cost_units = 0_u32;
        let mut memory_bytes = 0_usize;
        let mut marks = Vec::with_capacity(self.marks.len());

        for entry in self.marks.values() {
            if entry.visible && !self.capture_hidden {
                visible_mark_count += 1;
                paint_cost_units = paint_cost_units.saturating_add(entry.paint_cost_units);
            } else {
                hidden_mark_count += 1;
            }
            let decision_id = match &entry.spec.geometry {
                GuidanceMarkGeometry::PendingDecision { decision_id, .. } => {
                    pending_decision_count += 1;
                    Some(decision_id.clone())
                }
                _ => None,
            };
            memory_bytes = memory_bytes.saturating_add(entry.memory_bytes);
            marks.push(GuidanceMarkSummary {
                id: entry.spec.id.clone(),
                session_id: entry.spec.scope.session_id.clone(),
                generation: entry.spec.scope.generation,
                kind: entry.spec.geometry.kind_tag(),
                authority: entry.spec.authority,
                visible: entry.visible && !self.capture_hidden,
                hidden_reason: if self.capture_hidden {
                    Some(GuidanceClearReason::CaptureBarrierHidden)
                } else {
                    entry.hidden_reason
                },
                decision_id,
                first_paint_us: entry.first_paint_us,
                expires_at_ms: entry.expires_at_ms,
            });
        }

        GuidanceStatus {
            active_mark_count: self.marks.len() as u32,
            pending_decision_count,
            visible_mark_count,
            hidden_mark_count,
            paint_cost_units,
            memory_bytes: memory_bytes.min(u32::MAX as usize) as u32,
            reduced_motion: self.reduced_motion,
            capture_hidden: self.capture_hidden,
            screen_locked: self.screen_locked,
            permission_lost: self.permission_lost,
            last_first_paint_us: self.last_first_paint_us,
            last_pending_decision_first_paint_us: self.last_pending_decision_first_paint_us,
            last_clear_us: self.last_clear_us,
            marks,
            counters: self.counters.clone(),
        }
    }

    pub fn apply(
        &mut self,
        command: GuidanceCommand,
        now_ms: u64,
        now: Instant,
    ) -> GuidanceApplyOutcome {
        let _ = self.expire(now_ms, now);
        match command {
            GuidanceCommand::UpsertMark { mark } => self.upsert_mark(*mark, now_ms, now),
            GuidanceCommand::RemoveMark {
                session_id,
                generation,
                mark_id,
                reason: _,
            } => self.remove_mark(&session_id, generation, &mark_id, now),
            GuidanceCommand::ClearSession {
                session_id,
                generation,
                reason: _,
            } => self.clear_session(&session_id, generation, now),
            GuidanceCommand::ClearAll { reason: _ } => self.clear_all(now),
            GuidanceCommand::Invalidate { event } => self.invalidate(event, now),
            GuidanceCommand::UpdateTarget { observation } => {
                self.update_target_observation(observation)
            }
            GuidanceCommand::SetReducedMotion { enabled } => {
                let changed = self.reduced_motion != enabled;
                self.reduced_motion = enabled;
                if changed {
                    self.bump_revision();
                }
                GuidanceApplyOutcome {
                    ok: true,
                    changed,
                    diagnostics: Vec::new(),
                }
            }
            GuidanceCommand::Status => GuidanceApplyOutcome {
                ok: true,
                changed: false,
                diagnostics: Vec::new(),
            },
        }
    }

    /// Expires marks whose lifetime elapsed. Returns how many marks expired.
    pub fn expire(&mut self, now_ms: u64, now: Instant) -> usize {
        let before = self.marks.len();
        self.marks.retain(|_, mark| mark.expires_at_ms > now_ms);
        let removed = before.saturating_sub(self.marks.len());
        if removed > 0 {
            self.counters.expired = self.counters.expired.saturating_add(removed as u64);
            if self.marks.is_empty() {
                self.pending_clear_started = Some(now);
            }
            self.bump_revision();
        }
        removed
    }

    /// Validates all active marks against current environment, target, space,
    /// owner, revision, and screen state for one rendered frame.
    pub fn resolve_frame(
        &mut self,
        env: &PresentationEnv,
        now_ms: u64,
        now: Instant,
    ) -> ResolvedGuidanceFrame {
        let _ = self.expire(now_ms, now);

        if env.screen_locked {
            if !self.screen_locked {
                self.screen_locked = true;
            }
            if !self.marks.is_empty() {
                let removed = self.marks.len() as u64;
                self.marks.clear();
                self.counters.invalidated = self.counters.invalidated.saturating_add(removed);
                self.pending_clear_started = Some(now);
                self.bump_revision();
            }
            return ResolvedGuidanceFrame {
                revision: self.revision,
                ..Default::default()
            };
        }

        if self.screen_locked || self.permission_lost {
            if !self.marks.is_empty() {
                let removed = self.marks.len() as u64;
                self.marks.clear();
                self.counters.invalidated = self.counters.invalidated.saturating_add(removed);
                self.pending_clear_started = Some(now);
                self.bump_revision();
            }
            return ResolvedGuidanceFrame {
                revision: self.revision,
                ..Default::default()
            };
        }

        if self.capture_hidden {
            return ResolvedGuidanceFrame {
                revision: self.revision,
                ..Default::default()
            };
        }

        let mut to_remove: Vec<(String, GuidanceClearReason)> = Vec::new();
        let mut resolved = Vec::new();
        let mut total_paint_cost = 0_u32;
        let mut animating = false;
        let mut unique_window_id: Option<Option<String>> = None;

        for (id, entry) in &mut self.marks {
            if entry.spec.require_capture_exclusion && !env.capture_exclusion_proven {
                if entry.visible
                    || entry.hidden_reason != Some(GuidanceClearReason::CaptureExclusionUnsupported)
                {
                    self.counters.hidden_on_capture_fallback =
                        self.counters.hidden_on_capture_fallback.saturating_add(1);
                }
                entry.visible = false;
                entry.hidden_reason = Some(GuidanceClearReason::CaptureExclusionUnsupported);
                continue;
            }

            if let Some(screen_id) = entry.spec.scope.screen_id.as_deref()
                && !env.screens.is_empty()
                && !env.screens.iter().any(|s| s.screen_id == screen_id)
            {
                to_remove.push((id.clone(), GuidanceClearReason::TargetDisappeared));
                continue;
            }

            let target_bounds = match validate_target_for_entry(entry, &self.observations, env) {
                TargetCheck::Valid(bounds) => bounds,
                TargetCheck::Hide(reason) => {
                    entry.visible = false;
                    entry.hidden_reason = Some(reason);
                    continue;
                }
                TargetCheck::Remove(reason) => {
                    to_remove.push((id.clone(), reason));
                    continue;
                }
            };

            let Some(geometry) = resolve_geometry(entry, target_bounds, &env.screens) else {
                to_remove.push((id.clone(), GuidanceClearReason::TargetMovedWithoutTransform));
                continue;
            };

            if total_paint_cost.saturating_add(entry.paint_cost_units)
                > GUIDANCE_MAX_PAINT_COST_UNITS
            {
                entry.visible = false;
                entry.hidden_reason = Some(GuidanceClearReason::Superseded);
                continue;
            }

            entry.visible = true;
            entry.hidden_reason = None;
            total_paint_cost = total_paint_cost.saturating_add(entry.paint_cost_units);

            let effective_reduced_motion =
                self.reduced_motion || entry.spec.reduced_motion.unwrap_or(false);
            if !effective_reduced_motion
                && matches!(
                    entry.spec.geometry.kind_tag(),
                    GuidanceMarkKindTag::Halo | GuidanceMarkKindTag::PendingDecision
                )
            {
                animating = true;
            }

            let mark_window = entry.spec.scope.target.window_id.clone();
            unique_window_id = match unique_window_id {
                None => Some(mark_window.clone()),
                Some(existing) if existing == mark_window => Some(existing),
                Some(_) => Some(None),
            };

            resolved.push(ResolvedGuidanceMark {
                id: entry.spec.id.clone(),
                session_id: entry.spec.scope.session_id.clone(),
                kind: entry.spec.geometry.kind_tag(),
                tone: entry.spec.tone,
                reduced_motion: effective_reduced_motion,
                geometry,
                screen_id: entry.spec.scope.screen_id.clone(),
                window_id: mark_window,
                paint_cost_units: entry.paint_cost_units,
            });
        }

        if !to_remove.is_empty() {
            for (id, _) in &to_remove {
                self.marks.remove(id);
            }
            self.counters.invalidated = self
                .counters
                .invalidated
                .saturating_add(to_remove.len() as u64);
            if self.marks.is_empty() {
                self.pending_clear_started = Some(now);
            }
            self.bump_revision();
        }

        ResolvedGuidanceFrame {
            marks: resolved,
            animating,
            total_paint_cost,
            stacking_window_id: unique_window_id.flatten(),
            revision: self.revision,
        }
    }

    /// Records that `frame` has actually been submitted to a drawable surface.
    pub fn record_presented(&mut self, frame: &ResolvedGuidanceFrame, now: Instant) {
        self.last_presented_revision = frame.revision;
        for mark in &frame.marks {
            if let Some(entry) = self.marks.get_mut(&mark.id)
                && entry.first_paint_us.is_none()
            {
                let elapsed_us = now
                    .saturating_duration_since(entry.created_at)
                    .as_micros()
                    .min(u128::from(u64::MAX)) as u64;
                entry.first_paint_us = Some(elapsed_us);
                self.last_first_paint_us = Some(elapsed_us);
                if mark.kind == GuidanceMarkKindTag::PendingDecision {
                    self.last_pending_decision_first_paint_us = Some(elapsed_us);
                }
            }
        }
        if frame.is_empty()
            && let Some(clear_started) = self.pending_clear_started.take()
        {
            let clear_us = now
                .saturating_duration_since(clear_started)
                .as_micros()
                .min(u128::from(u64::MAX)) as u64;
            self.last_clear_us = Some(clear_us);
        }
    }

    fn upsert_mark(
        &mut self,
        mut spec: GuidanceMarkSpec,
        now_ms: u64,
        now: Instant,
    ) -> GuidanceApplyOutcome {
        if self.permission_lost {
            return rejected(
                "GuidancePermissionLost",
                "Guidance annotations are disabled after permission loss.",
                None,
            );
        }

        if let Err(reason) = validate_and_sanitize_spec(&mut spec) {
            self.counters.rejected_bounds = self.counters.rejected_bounds.saturating_add(1);
            return rejected("GuidanceInvalidMark", reason, Some(spec.id));
        }

        // Cross-session isolation: a foreign session may never overwrite another session's mark.
        if let Some(existing) = self.marks.get(&spec.id)
            && existing.spec.scope.session_id != spec.scope.session_id
        {
            self.counters.rejected_foreign_session =
                self.counters.rejected_foreign_session.saturating_add(1);
            return rejected(
                "GuidanceForeignSessionRejected",
                "Another session owns this guidance mark and cannot be overwritten.",
                Some(format!(
                    "mark_id={} caller_session={}",
                    spec.id, spec.scope.session_id
                )),
            );
        }

        // Generation monotonicity per session.
        let session_id = spec.scope.session_id.clone();
        let current_gen = self
            .session_generations
            .get(&session_id)
            .copied()
            .unwrap_or(0);
        if spec.scope.generation < current_gen {
            self.counters.rejected_stale_generation =
                self.counters.rejected_stale_generation.saturating_add(1);
            return rejected(
                "GuidanceStaleGeneration",
                "Guidance mark generation is older than the session's current generation.",
                Some(format!(
                    "session={} generation={} current={}",
                    session_id, spec.scope.generation, current_gen
                )),
            );
        }

        // Per-session update rate limit.
        if !self.check_and_record_rate(&session_id, now_ms) {
            self.counters.rejected_rate_limit = self.counters.rejected_rate_limit.saturating_add(1);
            return rejected(
                "GuidanceRateLimited",
                "Guidance update rate limit exceeded for this session.",
                Some(format!(
                    "session={} limit_per_sec={GUIDANCE_MAX_UPDATES_PER_SEC}",
                    session_id
                )),
            );
        }

        // Advancing session generation invalidates older-generation marks for that session.
        if spec.scope.generation > current_gen {
            self.session_generations
                .insert(session_id.clone(), spec.scope.generation);
            let before = self.marks.len();
            self.marks.retain(|_, mark| {
                mark.spec.scope.session_id != session_id
                    || mark.spec.scope.generation >= spec.scope.generation
            });
            let superseded = before.saturating_sub(self.marks.len()) as u64;
            self.counters.invalidated = self.counters.invalidated.saturating_add(superseded);
        }

        let replacing = self.marks.contains_key(&spec.id);
        if !replacing && self.marks.len() >= GUIDANCE_MAX_MARKS {
            self.counters.rejected_bounds = self.counters.rejected_bounds.saturating_add(1);
            return rejected(
                "GuidanceMarkLimitReached",
                "Maximum active guidance mark count reached.",
                Some(format!("max={GUIDANCE_MAX_MARKS}")),
            );
        }

        let new_memory = estimate_mark_memory_bytes(&spec);
        let new_paint_cost = spec.geometry.paint_cost_units();
        let old_memory = self.marks.get(&spec.id).map_or(0, |m| m.memory_bytes);
        let old_paint_cost = self.marks.get(&spec.id).map_or(0, |m| m.paint_cost_units);
        let current_memory: usize = self.marks.values().map(|m| m.memory_bytes).sum();
        let current_paint_cost: u32 = self.marks.values().map(|m| m.paint_cost_units).sum();

        if current_memory
            .saturating_sub(old_memory)
            .saturating_add(new_memory)
            > GUIDANCE_MAX_TOTAL_MEMORY_BYTES
        {
            self.counters.rejected_bounds = self.counters.rejected_bounds.saturating_add(1);
            return rejected(
                "GuidanceMemoryBudgetExceeded",
                "Guidance annotation store memory budget exceeded.",
                Some(format!("max_bytes={GUIDANCE_MAX_TOTAL_MEMORY_BYTES}")),
            );
        }
        if current_paint_cost
            .saturating_sub(old_paint_cost)
            .saturating_add(new_paint_cost)
            > GUIDANCE_MAX_PAINT_COST_UNITS
        {
            self.counters.rejected_bounds = self.counters.rejected_bounds.saturating_add(1);
            return rejected(
                "GuidancePaintBudgetExceeded",
                "Guidance per-frame paint cost budget exceeded.",
                Some(format!("max_units={GUIDANCE_MAX_PAINT_COST_UNITS}")),
            );
        }

        let max_ttl = match spec.geometry {
            GuidanceMarkGeometry::PendingDecision { .. } => GUIDANCE_MAX_PENDING_DECISION_TTL_MS,
            _ => GUIDANCE_MAX_TTL_MS,
        };
        let requested_ttl = spec.ttl_ms.unwrap_or(GUIDANCE_DEFAULT_TTL_MS);
        let clamped_ttl = requested_ttl.clamp(GUIDANCE_MIN_TTL_MS, max_ttl);
        let mut diagnostics = Vec::new();
        if spec.ttl_ms.is_some() && clamped_ttl != requested_ttl {
            diagnostics.push(diagnostic(
                "GuidanceTtlClamped",
                "Guidance mark TTL was clamped to policy bounds.",
                Some(format!(
                    "mark_id={} requested_ms={requested_ttl} clamped_ms={clamped_ttl}",
                    spec.id
                )),
            ));
        }
        spec.ttl_ms = Some(clamped_ttl);

        let initial_target_bounds =
            lookup_observation(&self.observations, &spec.scope.target).and_then(|obs| obs.bounds);

        let id = spec.id.clone();
        self.marks.insert(
            id,
            StoredMark {
                spec,
                created_at: now,
                expires_at_ms: now_ms.saturating_add(clamped_ttl),
                first_paint_us: None,
                memory_bytes: new_memory,
                paint_cost_units: new_paint_cost,
                initial_target_bounds,
                visible: !self.screen_locked,
                hidden_reason: self
                    .screen_locked
                    .then_some(GuidanceClearReason::ScreenLocked),
            },
        );
        self.pending_clear_started = None;
        if replacing {
            self.counters.replaced = self.counters.replaced.saturating_add(1);
        } else {
            self.counters.created = self.counters.created.saturating_add(1);
        }
        self.bump_revision();
        GuidanceApplyOutcome {
            ok: true,
            changed: true,
            diagnostics,
        }
    }

    fn remove_mark(
        &mut self,
        session_id: &str,
        generation: u64,
        mark_id: &str,
        now: Instant,
    ) -> GuidanceApplyOutcome {
        let Some(existing) = self.marks.get(mark_id) else {
            return GuidanceApplyOutcome {
                ok: true,
                changed: false,
                diagnostics: Vec::new(),
            };
        };
        if existing.spec.scope.session_id != session_id {
            self.counters.rejected_foreign_session =
                self.counters.rejected_foreign_session.saturating_add(1);
            return rejected(
                "GuidanceForeignSessionRejected",
                "Another session owns this guidance mark and cannot remove it.",
                Some(format!("mark_id={mark_id} caller_session={session_id}")),
            );
        }
        if generation < existing.spec.scope.generation {
            self.counters.rejected_stale_generation =
                self.counters.rejected_stale_generation.saturating_add(1);
            return rejected(
                "GuidanceStaleGeneration",
                "Cannot remove guidance mark with an older generation.",
                Some(format!(
                    "mark_id={mark_id} generation={generation} owner_generation={}",
                    existing.spec.scope.generation
                )),
            );
        }
        self.marks.remove(mark_id);
        self.counters.cleared = self.counters.cleared.saturating_add(1);
        if self.marks.is_empty() {
            self.pending_clear_started = Some(now);
        }
        self.bump_revision();
        GuidanceApplyOutcome {
            ok: true,
            changed: true,
            diagnostics: Vec::new(),
        }
    }

    fn clear_session(
        &mut self,
        session_id: &str,
        generation: Option<u64>,
        now: Instant,
    ) -> GuidanceApplyOutcome {
        if session_id.trim().is_empty() || session_id.len() > GUIDANCE_MAX_ID_BYTES {
            return rejected(
                "GuidanceInvalidSession",
                "session_id must be non-empty and within bounds.",
                None,
            );
        }
        let before = self.marks.len();
        self.marks.retain(|_, mark| {
            if mark.spec.scope.session_id != session_id {
                return true;
            }
            if let Some(max_generation) = generation {
                // Only clear marks at or below the requested generation.
                return mark.spec.scope.generation > max_generation;
            }
            false
        });
        let removed = before.saturating_sub(self.marks.len());
        if removed > 0 {
            self.counters.cleared = self.counters.cleared.saturating_add(removed as u64);
            if self.marks.is_empty() {
                self.pending_clear_started = Some(now);
            }
            self.bump_revision();
        }
        GuidanceApplyOutcome {
            ok: true,
            changed: removed > 0,
            diagnostics: Vec::new(),
        }
    }

    pub fn clear_all(&mut self, now: Instant) -> GuidanceApplyOutcome {
        let removed = self.marks.len();
        self.marks.clear();
        if removed > 0 {
            self.counters.cleared = self.counters.cleared.saturating_add(removed as u64);
            self.pending_clear_started = Some(now);
            self.bump_revision();
        }
        GuidanceApplyOutcome {
            ok: true,
            changed: removed > 0,
            diagnostics: Vec::new(),
        }
    }

    fn invalidate(
        &mut self,
        event: GuidanceInvalidationEvent,
        now: Instant,
    ) -> GuidanceApplyOutcome {
        let before = self.marks.len();
        match event {
            GuidanceInvalidationEvent::TargetMovedWithoutTransform { window_id } => {
                for (key, obs) in &mut self.observations {
                    if key.window_id == window_id {
                        obs.has_reliable_transform = false;
                    }
                }
                self.marks.retain(|_, mark| {
                    mark.spec.scope.target.window_id.as_deref() != Some(window_id.as_str())
                });
            }
            GuidanceInvalidationEvent::TargetDisappeared {
                window_id,
                control_id,
            } => {
                self.observations.retain(|key, _| {
                    key.window_id != window_id
                        || (control_id.is_some() && key.control_id != control_id)
                });
                self.marks.retain(|_, mark| {
                    let same_win =
                        mark.spec.scope.target.window_id.as_deref() == Some(window_id.as_str());
                    if !same_win {
                        return true;
                    }
                    match control_id.as_deref() {
                        Some(cid) => mark.spec.scope.target.control_id.as_deref() != Some(cid),
                        None => false,
                    }
                });
            }
            GuidanceInvalidationEvent::TargetOwnerChanged {
                window_id,
                new_owner_pid,
            } => {
                for (key, obs) in &mut self.observations {
                    if key.window_id == window_id {
                        obs.owner_pid = Some(new_owner_pid);
                    }
                }
                self.marks.retain(|_, mark| {
                    if mark.spec.scope.target.window_id.as_deref() != Some(window_id.as_str()) {
                        return true;
                    }
                    mark.spec.scope.target.owner_pid == Some(new_owner_pid)
                });
            }
            GuidanceInvalidationEvent::TargetAmbiguous { window_id } => {
                for (key, obs) in &mut self.observations {
                    if key.window_id == window_id {
                        obs.ambiguous = true;
                    }
                }
                self.marks.retain(|_, mark| {
                    mark.spec.scope.target.window_id.as_deref() != Some(window_id.as_str())
                });
            }
            GuidanceInvalidationEvent::SpaceBecameInactive { screen_id } => {
                self.marks.retain(|_, mark| match screen_id.as_deref() {
                    Some(sid) => mark.spec.scope.screen_id.as_deref() != Some(sid),
                    None => mark.spec.scope.target.window_id.is_none(),
                });
            }
            GuidanceInvalidationEvent::ScreenLocked => {
                self.screen_locked = true;
                self.marks.clear();
            }
            GuidanceInvalidationEvent::ScreenUnlocked => {
                self.screen_locked = false;
            }
            GuidanceInvalidationEvent::PermissionLost => {
                self.permission_lost = true;
                self.marks.clear();
            }
            GuidanceInvalidationEvent::SessionStopped { session_id }
            | GuidanceInvalidationEvent::SessionDisconnected { session_id } => {
                self.marks
                    .retain(|_, mark| mark.spec.scope.session_id != session_id);
                self.session_update_timestamps.remove(&session_id);
            }
            GuidanceInvalidationEvent::GenerationSuperseded {
                session_id,
                new_generation,
            } => {
                let entry = self
                    .session_generations
                    .entry(session_id.clone())
                    .or_insert(0);
                if new_generation > *entry {
                    *entry = new_generation;
                }
                self.marks.retain(|_, mark| {
                    mark.spec.scope.session_id != session_id
                        || mark.spec.scope.generation >= new_generation
                });
            }
            GuidanceInvalidationEvent::DecisionResolved {
                session_id,
                decision_id,
                outcome:
                    PendingDecisionOutcome::Approved
                    | PendingDecisionOutcome::Refused
                    | PendingDecisionOutcome::Stopped
                    | PendingDecisionOutcome::Superseded
                    | PendingDecisionOutcome::TargetStale,
            } => {
                self.marks.retain(|_, mark| {
                    if mark.spec.scope.session_id != session_id {
                        return true;
                    }
                    !matches!(
                        &mark.spec.geometry,
                        GuidanceMarkGeometry::PendingDecision {
                            decision_id: id,
                            ..
                        } if id == &decision_id
                    )
                });
            }
        }

        let removed = before.saturating_sub(self.marks.len());
        if removed > 0 {
            self.counters.invalidated = self.counters.invalidated.saturating_add(removed as u64);
            if self.marks.is_empty() {
                self.pending_clear_started = Some(now);
            }
            self.bump_revision();
        }
        GuidanceApplyOutcome {
            ok: true,
            changed: removed > 0,
            diagnostics: Vec::new(),
        }
    }

    fn update_target_observation(
        &mut self,
        observation: GuidanceTargetObservation,
    ) -> GuidanceApplyOutcome {
        if observation.window_id.trim().is_empty()
            || observation.window_id.len() > GUIDANCE_MAX_ID_BYTES
        {
            return rejected(
                "GuidanceInvalidObservation",
                "Target observation window_id must be non-empty and within bounds.",
                None,
            );
        }
        if let Some(bounds) = observation.bounds
            && !bounds.is_valid()
        {
            return rejected(
                "GuidanceInvalidObservation",
                "Target observation bounds must be finite and positive.",
                Some(observation.window_id),
            );
        }
        let key = TargetKey {
            window_id: observation.window_id.clone(),
            control_id: observation.control_id.clone(),
        };
        // Record initial bounds for existing marks that did not have one yet.
        for mark in self.marks.values_mut() {
            if mark.initial_target_bounds.is_none()
                && mark.spec.scope.target.window_id.as_deref() == Some(key.window_id.as_str())
                && (key.control_id.is_none() || mark.spec.scope.target.control_id == key.control_id)
            {
                mark.initial_target_bounds = observation.bounds;
            }
        }
        self.observations.insert(key, observation);
        // Keep bounded observation cache size.
        if self.observations.len() > GUIDANCE_MAX_MARKS * 4 {
            let active_windows: Vec<String> = self
                .marks
                .values()
                .filter_map(|m| m.spec.scope.target.window_id.clone())
                .collect();
            self.observations
                .retain(|k, _| active_windows.iter().any(|w| w == &k.window_id));
        }
        self.bump_revision();
        GuidanceApplyOutcome {
            ok: true,
            changed: true,
            diagnostics: Vec::new(),
        }
    }

    fn check_and_record_rate(&mut self, session_id: &str, now_ms: u64) -> bool {
        let queue = self
            .session_update_timestamps
            .entry(session_id.to_string())
            .or_default();
        let cutoff = now_ms.saturating_sub(RATE_WINDOW_MS);
        while queue.front().is_some_and(|&ts| ts <= cutoff) {
            let _ = queue.pop_front();
        }
        if queue.len() >= GUIDANCE_MAX_UPDATES_PER_SEC as usize {
            return false;
        }
        queue.push_back(now_ms);
        true
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1).max(1);
    }
}

enum TargetCheck {
    Valid(Option<GuidanceRect>),
    Hide(GuidanceClearReason),
    Remove(GuidanceClearReason),
}

fn validate_target_for_entry(
    entry: &mut StoredMark,
    observations: &HashMap<TargetKey, GuidanceTargetObservation>,
    env: &PresentationEnv,
) -> TargetCheck {
    let target = &entry.spec.scope.target;
    let Some(window_id) = target.window_id.as_deref() else {
        return match entry.spec.anchor {
            GuidanceAnchor::TargetRelative { .. } => {
                TargetCheck::Remove(GuidanceClearReason::TargetDisappeared)
            }
            _ => TargetCheck::Valid(None),
        };
    };

    // Check live window-server facts first if the platform supplied them.
    let live = env.live_targets.get(window_id);
    if let Some(live) = live {
        if !live.present_on_screen {
            return TargetCheck::Remove(GuidanceClearReason::TargetDisappeared);
        }
        if !live.on_active_space {
            return TargetCheck::Remove(GuidanceClearReason::InactiveSpace);
        }
        if live.ambiguous {
            return TargetCheck::Remove(GuidanceClearReason::TargetAmbiguous);
        }
        if let (Some(expected_pid), Some(actual_pid)) = (target.owner_pid, live.owner_pid)
            && expected_pid != actual_pid
        {
            return TargetCheck::Remove(GuidanceClearReason::OwnerChanged);
        }
        if let (Some(expected_screen), Some(actual_screen)) = (
            entry.spec.scope.screen_id.as_deref(),
            live.screen_id.as_deref(),
        ) && expected_screen != actual_screen
        {
            return TargetCheck::Remove(GuidanceClearReason::TargetMovedWithoutTransform);
        }
    }

    let obs = lookup_observation(observations, target);
    if let Some(obs) = obs {
        if !obs.on_active_space {
            return TargetCheck::Remove(GuidanceClearReason::InactiveSpace);
        }
        if obs.ambiguous {
            return TargetCheck::Remove(GuidanceClearReason::TargetAmbiguous);
        }
        if let (Some(expected_pid), Some(actual_pid)) = (target.owner_pid, obs.owner_pid)
            && expected_pid != actual_pid
        {
            return TargetCheck::Remove(GuidanceClearReason::OwnerChanged);
        }
        if let (Some(expected_rev), Some(actual_rev)) =
            (target.target_revision, obs.target_revision)
            && expected_rev != actual_rev
        {
            return TargetCheck::Remove(GuidanceClearReason::TargetStale);
        }
        if let (Some(expected_screen), Some(actual_screen)) = (
            entry.spec.scope.screen_id.as_deref(),
            obs.screen_id.as_deref(),
        ) && expected_screen != actual_screen
        {
            return TargetCheck::Remove(GuidanceClearReason::TargetMovedWithoutTransform);
        }
        if !obs.has_reliable_transform {
            return TargetCheck::Remove(GuidanceClearReason::TargetMovedWithoutTransform);
        }
    }

    let current_bounds = obs
        .and_then(|o| o.bounds)
        .or_else(|| live.and_then(|l| l.bounds));

    if let (Some(initial), Some(current)) = (entry.initial_target_bounds, current_bounds) {
        let moved = (initial.x - current.x).abs() > 0.5
            || (initial.y - current.y).abs() > 0.5
            || (initial.width - current.width).abs() > 0.5
            || (initial.height - current.height).abs() > 0.5;
        if moved && !matches!(entry.spec.anchor, GuidanceAnchor::TargetRelative { .. }) {
            // Moved without a target-relative re-anchoring transform: never retain stale pixels.
            return TargetCheck::Remove(GuidanceClearReason::TargetMovedWithoutTransform);
        }
    } else if entry.initial_target_bounds.is_none() && current_bounds.is_some() {
        entry.initial_target_bounds = current_bounds;
    }

    if matches!(entry.spec.anchor, GuidanceAnchor::TargetRelative { .. }) {
        let Some(bounds) = current_bounds.filter(GuidanceRect::is_valid) else {
            // Re-anchor only when the original control/window is proved current.
            return TargetCheck::Hide(GuidanceClearReason::TargetDisappeared);
        };
        return TargetCheck::Valid(Some(bounds));
    }

    TargetCheck::Valid(current_bounds)
}

fn lookup_observation<'a>(
    observations: &'a HashMap<TargetKey, GuidanceTargetObservation>,
    target: &sky_cua_platform::model::GuidanceTargetRef,
) -> Option<&'a GuidanceTargetObservation> {
    let window_id = target.window_id.as_deref()?;
    if let Some(control_id) = target.control_id.as_deref()
        && let Some(obs) = observations.get(&TargetKey {
            window_id: window_id.to_string(),
            control_id: Some(control_id.to_string()),
        })
    {
        return Some(obs);
    }
    observations.get(&TargetKey {
        window_id: window_id.to_string(),
        control_id: None,
    })
}

fn resolve_geometry(
    entry: &StoredMark,
    target_bounds: Option<GuidanceRect>,
    screens: &[ScreenDescriptor],
) -> Option<ResolvedMarkGeometry> {
    let map_point = |p: Point2| -> Option<Point2> {
        match &entry.spec.anchor {
            GuidanceAnchor::TargetRelative { normalized } => {
                let bounds = target_bounds?;
                if *normalized {
                    Some(Point2 {
                        x: bounds.x + p.x * bounds.width,
                        y: bounds.y + p.y * bounds.height,
                    })
                } else {
                    Some(Point2 {
                        x: bounds.x + p.x,
                        y: bounds.y + p.y,
                    })
                }
            }
            GuidanceAnchor::PixelRegion { transform, .. } => transform.to_desktop_logical(p),
            GuidanceAnchor::DesktopLogical => (p.x.is_finite() && p.y.is_finite()).then_some(p),
            GuidanceAnchor::OutputLocal => {
                let screen_id = entry.spec.scope.screen_id.as_deref()?;
                let screen = screens.iter().find(|s| s.screen_id == screen_id)?;
                Some(Point2 {
                    x: screen.origin_x + p.x,
                    y: screen.origin_y + p.y,
                })
            }
        }
    };

    let map_rect = |r: GuidanceRect| -> Option<GuidanceRect> {
        match &entry.spec.anchor {
            GuidanceAnchor::TargetRelative { normalized } => {
                let bounds = target_bounds?;
                let rect = if *normalized {
                    GuidanceRect {
                        x: bounds.x + r.x * bounds.width,
                        y: bounds.y + r.y * bounds.height,
                        width: r.width * bounds.width,
                        height: r.height * bounds.height,
                    }
                } else {
                    GuidanceRect {
                        x: bounds.x + r.x,
                        y: bounds.y + r.y,
                        width: r.width,
                        height: r.height,
                    }
                };
                rect.is_valid().then_some(rect)
            }
            GuidanceAnchor::PixelRegion { transform, .. } => transform.rect_to_desktop_logical(r),
            GuidanceAnchor::DesktopLogical => r.is_valid().then_some(r),
            GuidanceAnchor::OutputLocal => {
                let origin = map_point(Point2 { x: r.x, y: r.y })?;
                let rect = GuidanceRect {
                    x: origin.x,
                    y: origin.y,
                    width: r.width,
                    height: r.height,
                };
                rect.is_valid().then_some(rect)
            }
        }
    };

    let scale_radius = |r: f32| -> f32 {
        match &entry.spec.anchor {
            GuidanceAnchor::PixelRegion { transform, .. } => {
                let s = ((transform.scale_x + transform.scale_y) * 0.5) as f32;
                (r * s).clamp(MIN_POINT_RADIUS_PX, MAX_HALO_RADIUS_PX)
            }
            _ => r,
        }
    };

    match &entry.spec.geometry {
        GuidanceMarkGeometry::Point {
            position,
            radius_px,
        } => Some(ResolvedMarkGeometry::Point {
            position: map_point(*position)?,
            radius_px: scale_radius(radius_px.unwrap_or(DEFAULT_POINT_RADIUS_PX)),
        }),
        GuidanceMarkGeometry::Halo { center, radius_px } => Some(ResolvedMarkGeometry::Halo {
            center: map_point(*center)?,
            radius_px: scale_radius(*radius_px),
        }),
        GuidanceMarkGeometry::Rectangle {
            bounds,
            corner_radius_px,
        } => Some(ResolvedMarkGeometry::Rectangle {
            bounds: map_rect(*bounds)?,
            corner_radius_px: corner_radius_px.unwrap_or(6.0),
        }),
        GuidanceMarkGeometry::Arrow { from, to } => Some(ResolvedMarkGeometry::Arrow {
            from: map_point(*from)?,
            to: map_point(*to)?,
        }),
        GuidanceMarkGeometry::Label { position, text } => Some(ResolvedMarkGeometry::Label {
            position: map_point(*position)?,
            text: text.clone(),
        }),
        GuidanceMarkGeometry::InkStroke { points, width_px } => {
            let mapped: Option<Vec<Point2>> = points.iter().copied().map(map_point).collect();
            Some(ResolvedMarkGeometry::InkStroke {
                points: mapped?,
                width_px: width_px.unwrap_or(DEFAULT_STROKE_WIDTH_PX),
            })
        }
        GuidanceMarkGeometry::PendingDecision {
            bounds,
            decision_id,
            action_hint,
        } => Some(ResolvedMarkGeometry::PendingDecision {
            bounds: map_rect(*bounds)?,
            decision_id: decision_id.clone(),
            action_hint: action_hint.clone(),
        }),
    }
}

fn validate_and_sanitize_spec(spec: &mut GuidanceMarkSpec) -> Result<(), &'static str> {
    if spec.id.trim().is_empty() || spec.id.len() > GUIDANCE_MAX_ID_BYTES {
        return Err("mark id must be non-empty and within bounds");
    }
    if spec.scope.session_id.trim().is_empty()
        || spec.scope.session_id.len() > GUIDANCE_MAX_ID_BYTES
    {
        return Err("session_id must be non-empty and within bounds");
    }
    if let Some(ref wid) = spec.scope.target.window_id
        && (wid.trim().is_empty() || wid.len() > GUIDANCE_MAX_ID_BYTES)
    {
        return Err("target window_id must be non-empty and within bounds");
    }
    if let Some(ref cid) = spec.scope.target.control_id
        && (cid.trim().is_empty() || cid.len() > GUIDANCE_MAX_ID_BYTES)
    {
        return Err("target control_id must be non-empty and within bounds");
    }
    if let Some(ref sid) = spec.scope.screen_id
        && (sid.trim().is_empty() || sid.len() > GUIDANCE_MAX_ID_BYTES)
    {
        return Err("screen_id must be non-empty and within bounds");
    }

    match &spec.anchor {
        GuidanceAnchor::TargetRelative { .. } => {
            if spec.scope.target.window_id.is_none() {
                return Err("target_relative anchor requires scope.target.window_id");
            }
        }
        GuidanceAnchor::PixelRegion { transform, .. } => {
            if !transform.is_valid() {
                return Err("pixel_region anchor requires a valid finite positive transform");
            }
        }
        GuidanceAnchor::OutputLocal => {
            if spec.scope.screen_id.is_none() {
                return Err("output_local anchor requires scope.screen_id");
            }
        }
        GuidanceAnchor::DesktopLogical => {}
    }

    match &mut spec.geometry {
        GuidanceMarkGeometry::Point {
            position,
            radius_px,
        } => {
            if !point_is_finite(*position) {
                return Err("point position must be finite");
            }
            if let Some(r) = radius_px
                && (!r.is_finite() || !(MIN_POINT_RADIUS_PX..=MAX_POINT_RADIUS_PX).contains(r))
            {
                return Err("point radius_px out of bounds");
            }
        }
        GuidanceMarkGeometry::Halo { center, radius_px } => {
            if !point_is_finite(*center) {
                return Err("halo center must be finite");
            }
            if !radius_px.is_finite()
                || !(MIN_HALO_RADIUS_PX..=MAX_HALO_RADIUS_PX).contains(radius_px)
            {
                return Err("halo radius_px out of bounds");
            }
        }
        GuidanceMarkGeometry::Rectangle {
            bounds,
            corner_radius_px,
        } => {
            if !bounds.is_valid() {
                return Err("rectangle bounds must be finite and positive");
            }
            if let Some(cr) = corner_radius_px
                && (!cr.is_finite() || !(0.0..=MAX_CORNER_RADIUS_PX).contains(cr))
            {
                return Err("rectangle corner_radius_px out of bounds");
            }
        }
        GuidanceMarkGeometry::Arrow { from, to } => {
            if !point_is_finite(*from) || !point_is_finite(*to) {
                return Err("arrow endpoints must be finite");
            }
            let dx = to.x - from.x;
            let dy = to.y - from.y;
            if (dx * dx + dy * dy).sqrt() < 1.0
                && !matches!(
                    spec.anchor,
                    GuidanceAnchor::TargetRelative { normalized: true }
                )
            {
                return Err("arrow endpoints must be distinct");
            }
        }
        GuidanceMarkGeometry::Label { position, text } => {
            if !point_is_finite(*position) {
                return Err("label position must be finite");
            }
            *text = sanitize_inert_label_text(text)?;
        }
        GuidanceMarkGeometry::InkStroke { points, width_px } => {
            if points.len() < 2 || points.len() > GUIDANCE_MAX_STROKE_POINTS {
                return Err("ink_stroke must contain between 2 and 32 points");
            }
            if !points.iter().copied().all(point_is_finite) {
                return Err("ink_stroke points must be finite");
            }
            if let Some(w) = width_px
                && (!w.is_finite() || !(MIN_STROKE_WIDTH_PX..=MAX_STROKE_WIDTH_PX).contains(w))
            {
                return Err("ink_stroke width_px out of bounds");
            }
        }
        GuidanceMarkGeometry::PendingDecision {
            bounds,
            decision_id,
            action_hint,
        } => {
            if !bounds.is_valid() {
                return Err("pending_decision bounds must be finite and positive");
            }
            if decision_id.trim().is_empty() || decision_id.len() > GUIDANCE_MAX_ID_BYTES {
                return Err("pending_decision decision_id must be non-empty and within bounds");
            }
            if let Some(hint) = action_hint.as_mut() {
                *hint = sanitize_inert_label_text(hint)?;
            }
            // Pending-decision marks are structurally feedback-only and use the distinct tone.
            spec.authority = GuidanceAuthority::PendingDecisionFeedbackOnly;
            spec.tone = GuidanceTone::PendingDecision;
        }
    }

    Ok(())
}

fn point_is_finite(point: Point2) -> bool {
    point.x.is_finite() && point.y.is_finite()
}

fn estimate_mark_memory_bytes(spec: &GuidanceMarkSpec) -> usize {
    let base = std::mem::size_of::<StoredMark>();
    let ids = spec.id.len()
        + spec.scope.session_id.len()
        + spec.scope.target.window_id.as_ref().map_or(0, String::len)
        + spec.scope.target.control_id.as_ref().map_or(0, String::len)
        + spec.scope.screen_id.as_ref().map_or(0, String::len);
    let payload = match &spec.geometry {
        GuidanceMarkGeometry::Label { text, .. } => text.len(),
        GuidanceMarkGeometry::InkStroke { points, .. } => {
            points.len() * std::mem::size_of::<Point2>()
        }
        GuidanceMarkGeometry::PendingDecision {
            decision_id,
            action_hint,
            ..
        } => decision_id.len() + action_hint.as_ref().map_or(0, String::len),
        _ => 0,
    };
    base + ids + payload
}

fn rejected(code: &str, message: &str, details: Option<String>) -> GuidanceApplyOutcome {
    GuidanceApplyOutcome {
        ok: false,
        changed: false,
        diagnostics: vec![diagnostic(code, message, details)],
    }
}
