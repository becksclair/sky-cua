//! Stateful preview router enforcing bounded budgets, idle downshift, expiring
//! secondary locator thumbnails, window-only isolation, purge-on-loss,
//! generation-change events, and dispatch refusal.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sky_cua_capture::regions::{Body, Limits, Regions, Request, Revision, Source};
use sky_cua_macos_core::display_topology::{
    AttachedSurfaceKind, BoundaryProjection, DeviceMatch, DisplayIdentity, InvalidationReason,
    ProjectionError, TopologySnapshot, TrackedWindowState, dominant_display_for_window,
    reconcile_window_boundary,
};
use sky_cua_platform::process::darwin::ProcessGeneration;
use tokio::sync::broadcast;

use super::dispatch::{
    DispatchRefusal, HitTestResult, ObservationTicket, TargetHitTester, ValidatedDispatch, ViewKind,
};
use super::{
    CaptureStreamBackend, CaptureTarget, GenerationChangeEvent, GenerationConsumer,
    OverlayObservationState, PreviewAuthority, RawBgraFrame, RoutedUpdate, RoutingError,
    ScopeBudget, SecondaryLocatorBudget, SecondaryLocatorThumbnail, ShareId, ShareKind, ShareRole,
    StreamHandle, StreamPacing,
};
use crate::capture::preview::Status;

/// Live accounting snapshot for tests and benchmarks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterMetrics {
    pub generation: u64,
    pub active_streams: usize,
    pub retained_bytes: usize,
    pub queued_encodes: usize,
    pub active_target: Option<ShareId>,
    pub active_pacing: StreamPacing,
    pub last_active_frame_age: Option<Duration>,
    pub last_wake_latency: Option<Duration>,
    pub session_locked: bool,
    pub needs_wake_revalidation: bool,
    pub captured_frames_by_display: BTreeMap<u32, u64>,
}

/// Token representing an in-flight or queued encode job fenced by generation
/// and per-share authority.
#[derive(Debug)]
pub struct QueuedEncodeGuard {
    share_id: ShareId,
    fence: Arc<AtomicU64>,
    expected_fence: u64,
}

impl QueuedEncodeGuard {
    #[must_use]
    pub fn share_id(&self) -> ShareId {
        self.share_id
    }

    #[must_use]
    pub fn is_live(&self) -> bool {
        self.fence.load(Ordering::Acquire) == self.expected_fence
    }
}

struct ShareState {
    kind: ShareKind,
    role: ShareRole,
    consent_generation: u64,
    revoked: bool,
    lost: bool,
    stream: Option<StreamHandle>,
    pacing: StreamPacing,
    last_reader_activity: Duration,
    last_change_activity: Duration,
    wake_requested_at: Option<Duration>,
    watermark: Duration,
    sequence: u64,
    latest_frame: Option<RawBgraFrame>,
    regions: Regions,
    boundary: Option<BoundaryProjection>,
    tracked_window: Option<TrackedWindowState>,
    resolved_display_id: Option<u32>,
    secondary_thumbnail: Option<SecondaryLocatorThumbnail>,
    last_thumbnail_request: Option<Duration>,
    encode_fence: Arc<AtomicU64>,
    queued_encodes: usize,
}

impl ShareState {
    fn new(
        kind: ShareKind,
        role: ShareRole,
        consent_generation: u64,
        budget: &ScopeBudget,
        now: Duration,
    ) -> Self {
        let limits = Limits::model().bounded(budget.max_dimensions, budget.max_encoded_bytes);
        Self {
            kind,
            role,
            consent_generation,
            revoked: false,
            lost: false,
            stream: None,
            pacing: StreamPacing::Stopped,
            last_reader_activity: now,
            last_change_activity: now,
            wake_requested_at: None,
            watermark: now,
            sequence: 0,
            latest_frame: None,
            regions: Regions::new(limits),
            boundary: None,
            tracked_window: None,
            resolved_display_id: None,
            secondary_thumbnail: None,
            last_thumbnail_request: None,
            encode_fence: Arc::new(AtomicU64::new(1)),
            queued_encodes: 0,
        }
    }

    fn is_live(&self, current_consent: u64) -> bool {
        !self.revoked && !self.lost && self.consent_generation == current_consent
    }

    fn retained_bytes(&self) -> usize {
        self.latest_frame.as_ref().map_or(0, RawBgraFrame::byte_len)
            + self.regions.retained_bytes()
            + self
                .secondary_thumbnail
                .as_ref()
                .map_or(0, |thumb| thumb.region.bytes.len())
    }

    /// Immediately purges held buffers, transformed crops/baselines, cached
    /// thumbnails, and queued encodes. Returns `(purged_buffers, cancelled_encodes)`.
    fn purge(&mut self, now: Duration) -> (usize, usize) {
        let mut purged = 0;
        if self.latest_frame.take().is_some() {
            purged += 1;
        }
        if self.regions.retained_bytes() > 0 {
            purged += 1;
        }
        self.regions.clear();
        if self.secondary_thumbnail.take().is_some() {
            purged += 1;
        }
        let cancelled = self.queued_encodes;
        self.queued_encodes = 0;
        self.encode_fence.fetch_add(1, Ordering::AcqRel);
        self.watermark = self.watermark.max(now);
        self.wake_requested_at = None;
        (purged, cancelled)
    }

    fn stop_and_purge<B: CaptureStreamBackend>(
        &mut self,
        backend: &B,
        now: Duration,
    ) -> (usize, usize) {
        if let Some(handle) = self.stream.take() {
            backend.stop_stream(handle);
        }
        self.pacing = StreamPacing::Stopped;
        self.purge(now)
    }
}

/// Routes bounded continuous preview bandwidth to at most one active target,
/// serves inexpensive expiring locator thumbnails on demand for explicitly
/// shared secondary displays, and publishes generation-change events on every
/// mapping or authority change.
pub struct PreviewRouter<B: CaptureStreamBackend> {
    backend: Arc<B>,
    budget: ScopeBudget,
    secondary_budget: SecondaryLocatorBudget,
    topology: TopologySnapshot,
    generation: u64,
    next_share_id: u64,
    needs_wake_revalidation: bool,
    shares: BTreeMap<ShareId, ShareState>,
    active_target: Option<ShareId>,
    consumers: Vec<Arc<dyn GenerationConsumer>>,
    events_tx: broadcast::Sender<GenerationChangeEvent>,
    last_active_frame_age: Option<Duration>,
    last_wake_latency: Option<Duration>,
}

impl<B: CaptureStreamBackend> PreviewRouter<B> {
    #[must_use]
    pub fn new(
        backend: Arc<B>,
        initial_topology: TopologySnapshot,
        budget: ScopeBudget,
        secondary_budget: SecondaryLocatorBudget,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(64);
        let locked = initial_topology.session_locked;
        Self {
            backend,
            budget: budget.clamped(),
            secondary_budget: secondary_budget.clamped(),
            topology: initial_topology,
            generation: 1,
            next_share_id: 1,
            needs_wake_revalidation: locked,
            shares: BTreeMap::new(),
            active_target: None,
            consumers: Vec::new(),
            events_tx,
            last_active_frame_age: None,
            last_wake_latency: None,
        }
    }

    /// Registers a synchronous invalidation consumer (e.g., #173 or a fake
    /// consumer in tests).
    pub fn register_consumer(&mut self, consumer: Arc<dyn GenerationConsumer>) {
        self.consumers.push(consumer);
    }

    /// Subscribes to generation-change events asynchronously.
    #[must_use]
    pub fn subscribe_generations(&self) -> broadcast::Receiver<GenerationChangeEvent> {
        self.events_tx.subscribe()
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn active_target(&self) -> Option<ShareId> {
        self.active_target
    }

    #[must_use]
    pub fn topology(&self) -> &TopologySnapshot {
        &self.topology
    }

    #[must_use]
    pub fn share_boundary(&self, share_id: ShareId) -> Option<&BoundaryProjection> {
        self.shares
            .get(&share_id)
            .and_then(|share| share.boundary.as_ref())
    }

    #[must_use]
    pub fn share_is_live(&self, share_id: ShareId) -> bool {
        let consent = self.topology.consent_generation;
        self.shares
            .get(&share_id)
            .is_some_and(|share| share.is_live(consent))
    }

    #[must_use]
    pub fn metrics(&self) -> RouterMetrics {
        let retained_bytes = self.shares.values().map(ShareState::retained_bytes).sum();
        let queued_encodes = self.shares.values().map(|s| s.queued_encodes).sum();
        let active_pacing = self
            .active_target
            .and_then(|id| self.shares.get(&id))
            .map_or(StreamPacing::Stopped, |share| share.pacing);
        RouterMetrics {
            generation: self.generation,
            active_streams: self.backend.active_stream_count(),
            retained_bytes,
            queued_encodes,
            active_target: self.active_target,
            active_pacing,
            last_active_frame_age: self.last_active_frame_age,
            last_wake_latency: self.last_wake_latency,
            session_locked: self.topology.session_locked,
            needs_wake_revalidation: self.needs_wake_revalidation,
            captured_frames_by_display: self.backend.captured_frames_by_display(),
        }
    }

    fn ensure_unlocked_and_valid(&self) -> Result<(), RoutingError> {
        if self.topology.session_locked {
            return Err(RoutingError::SessionLocked);
        }
        if self.needs_wake_revalidation {
            return Err(RoutingError::RevalidationRequired);
        }
        Ok(())
    }

    fn ensure_share_live(&self, share_id: ShareId, share: &ShareState) -> Result<(), RoutingError> {
        if share.revoked {
            return Err(RoutingError::ShareRevoked(share_id));
        }
        if share.consent_generation != self.topology.consent_generation {
            return Err(RoutingError::ConsentRevoked);
        }
        if share.lost {
            return Err(RoutingError::ShareLost(share_id));
        }
        Ok(())
    }

    fn demote_active_target(&mut self, now: Duration) -> Option<(ShareId, usize, usize)> {
        let prev_id = self.active_target.take()?;
        let prev = self.shares.get_mut(&prev_id)?;
        let (purged, cancelled) = prev.stop_and_purge(&*self.backend, now);
        prev.role = ShareRole::SecondaryShared;
        Some((prev_id, purged, cancelled))
    }

    fn register_share(
        &mut self,
        share_id: ShareId,
        mut entry: ShareState,
        capture_target: CaptureTarget,
        make_active: bool,
        now: Duration,
    ) -> Result<ShareId, RoutingError> {
        let mut purged = 0;
        let mut cancelled = 0;
        let mut affected = vec![share_id];
        let mut demoted_prev = None;
        if make_active {
            if let Some((prev_id, p, c)) = self.demote_active_target(now) {
                purged += p;
                cancelled += c;
                affected.push(prev_id);
                demoted_prev = Some(prev_id);
            }
            let handle = match self.backend.start_stream(
                share_id,
                capture_target,
                self.budget.active_max_fps,
                self.generation + 1,
            ) {
                Ok(handle) => handle,
                Err(status) => {
                    if let Some(prev_id) = demoted_prev {
                        self.publish_generation(
                            vec![InvalidationReason::ActiveTargetChanged],
                            vec![prev_id],
                            now,
                            purged,
                            cancelled,
                        );
                    }
                    return Err(RoutingError::Backend(status));
                }
            };
            entry.stream = Some(handle);
            entry.pacing = StreamPacing::Active {
                fps: self.budget.active_max_fps,
            };
            self.active_target = Some(share_id);
        }
        self.shares.insert(share_id, entry);
        if make_active {
            self.publish_generation(
                vec![InvalidationReason::ActiveTargetChanged],
                affected,
                now,
                purged,
                cancelled,
            );
        }
        Ok(share_id)
    }

    /// Explicitly authorizes a window-only share. The share remains strictly
    /// window-only even if the window later moves across displays or straddles
    /// a display boundary.
    pub fn authorize_window_share(
        &mut self,
        owner: ProcessGeneration,
        window: TrackedWindowState,
        make_active: bool,
        now: Duration,
    ) -> Result<ShareId, RoutingError> {
        self.ensure_unlocked_and_valid()?;
        if window.owner_pid != owner.pid
            || window.owner_started_at_micros != owner.started_at_micros
            || !window.on_screen
        {
            return Err(RoutingError::WindowUnavailable(window.window_id));
        }
        if let Some(sheet) = blocking_sheet(&window) {
            return Err(RoutingError::WindowBlockedBySheet(sheet));
        }
        let boundary = reconcile_window_for_topology(&window, &self.topology)
            .map_err(|_| RoutingError::WindowUnavailable(window.window_id))?;

        let share_id = ShareId(self.next_share_id);
        self.next_share_id += 1;
        let role = if make_active {
            ShareRole::PrimaryActive
        } else {
            ShareRole::SecondaryShared
        };
        let window_id = window.window_id;
        let mut entry = ShareState::new(
            ShareKind::Window { owner, window_id },
            role,
            self.topology.consent_generation,
            &self.budget,
            now,
        );
        entry.resolved_display_id = Some(boundary.primary_slice_display_id);
        entry.boundary = Some(boundary);
        entry.tracked_window = Some(window);

        self.register_share(
            share_id,
            entry,
            CaptureTarget::Window { owner, window_id },
            make_active,
            now,
        )
    }

    /// Explicitly authorizes a display share bound to its hardware
    /// [`DisplayIdentity`]. Rejects unverifiable or missing displays.
    /// Secondary shared displays run NO continuous capture stream.
    pub fn authorize_display_share(
        &mut self,
        identity: DisplayIdentity,
        make_active: bool,
        now: Duration,
    ) -> Result<ShareId, RoutingError> {
        self.ensure_unlocked_and_valid()?;
        if !identity.has_stable_identity() {
            return Err(RoutingError::UnverifiableDisplayIdentity);
        }
        let display = self
            .topology
            .find_physical_device(&identity)
            .cloned()
            .ok_or(RoutingError::DisplayUnavailable(identity.cg_display_id))?;
        if !display.is_usable() {
            return Err(RoutingError::DisplayUnavailable(
                display.identity.cg_display_id,
            ));
        }

        let share_id = ShareId(self.next_share_id);
        self.next_share_id += 1;
        let role = if make_active {
            ShareRole::PrimaryActive
        } else {
            ShareRole::SecondaryShared
        };
        let mut entry = ShareState::new(
            ShareKind::Display {
                identity: display.identity.clone(),
            },
            role,
            self.topology.consent_generation,
            &self.budget,
            now,
        );
        entry.resolved_display_id = Some(display.identity.cg_display_id);

        self.register_share(
            share_id,
            entry,
            CaptureTarget::Display {
                display_id: display.identity.cg_display_id,
                identity: display.identity,
            },
            make_active,
            now,
        )
    }

    /// Explicitly switches the active routed target to another already
    /// authorized live share. A secondary thumbnail request NEVER calls this.
    pub fn switch_active_target(
        &mut self,
        target: ShareId,
        now: Duration,
    ) -> Result<GenerationChangeEvent, RoutingError> {
        self.ensure_unlocked_and_valid()?;
        let share = self
            .shares
            .get(&target)
            .ok_or(RoutingError::ShareNotFound(target))?;
        self.ensure_share_live(target, share)?;
        let capture_target = self.capture_target_for(share)?;

        let mut purged = 0;
        let mut cancelled = 0;
        let mut affected = vec![target];
        let mut demoted_prev = None;
        if let Some((prev_id, p, c)) = self.demote_active_target(now) {
            purged += p;
            cancelled += c;
            demoted_prev = Some(prev_id);
            if prev_id != target {
                affected.push(prev_id);
            }
        }

        let next_gen = self.generation + 1;
        let handle = match self.backend.start_stream(
            target,
            capture_target,
            self.budget.active_max_fps,
            next_gen,
        ) {
            Ok(handle) => handle,
            Err(status) => {
                if let Some(prev_id) = demoted_prev {
                    self.publish_generation(
                        vec![InvalidationReason::ActiveTargetChanged],
                        vec![prev_id],
                        now,
                        purged,
                        cancelled,
                    );
                }
                return Err(RoutingError::Backend(status));
            }
        };

        let share = self.shares.get_mut(&target).unwrap();
        let (p, c) = share.purge(now);
        purged += p;
        cancelled += c;
        share.role = ShareRole::PrimaryActive;
        share.stream = Some(handle);
        share.pacing = StreamPacing::Active {
            fps: self.budget.active_max_fps,
        };
        share.last_reader_activity = now;
        share.last_change_activity = now;
        self.active_target = Some(target);

        Ok(self.publish_generation(
            vec![InvalidationReason::ActiveTargetChanged],
            affected,
            now,
            purged,
            cancelled,
        ))
    }

    /// Reserves a queued encode slot fenced by the share's current authority
    /// and generation. Revocation, lock, or invalidation immediately trips the
    /// guard so in-flight encoding aborts and discards its output.
    pub fn begin_queued_encode(
        &mut self,
        share_id: ShareId,
    ) -> Result<QueuedEncodeGuard, RoutingError> {
        self.ensure_unlocked_and_valid()?;
        {
            let share = self
                .shares
                .get(&share_id)
                .ok_or(RoutingError::ShareNotFound(share_id))?;
            self.ensure_share_live(share_id, share)?;
        }
        let share = self.shares.get_mut(&share_id).unwrap();
        share.queued_encodes += 1;
        let expected_fence = share.encode_fence.load(Ordering::Acquire);
        Ok(QueuedEncodeGuard {
            share_id,
            fence: Arc::clone(&share.encode_fence),
            expected_fence,
        })
    }

    /// Completes a previously reserved encode only if the share's fence never
    /// tripped while encoding.
    pub fn finish_queued_encode(&mut self, guard: QueuedEncodeGuard) -> Result<(), RoutingError> {
        if !guard.is_live() {
            return Err(RoutingError::Invalidated);
        }
        let Some(share) = self.shares.get_mut(&guard.share_id) else {
            return Err(RoutingError::ShareNotFound(guard.share_id));
        };
        share.queued_encodes = share.queued_encodes.saturating_sub(1);
        Ok(())
    }

    /// Revokes one share immediately while leaving every other authorized share
    /// live and untouched. Stops the revoked share's stream and purges its
    /// buffers, transformed crops, cached thumbnails, and queued encodes.
    pub fn revoke_share(
        &mut self,
        share_id: ShareId,
        now: Duration,
    ) -> Result<GenerationChangeEvent, RoutingError> {
        let share = self
            .shares
            .get_mut(&share_id)
            .ok_or(RoutingError::ShareNotFound(share_id))?;
        share.revoked = true;
        let (purged, cancelled) = share.stop_and_purge(&*self.backend, now);
        if self.active_target == Some(share_id) {
            self.active_target = None;
        }
        Ok(self.publish_generation(
            vec![InvalidationReason::ShareRevoked],
            vec![share_id],
            now,
            purged,
            cancelled,
        ))
    }

    /// Stops every stream, cancels all queued encodes, and purges all retained
    /// buffers, transformed crops, and thumbnails. Guarantees zero orphan
    /// streams after return.
    pub fn stop_all(&mut self, now: Duration) -> GenerationChangeEvent {
        let mut purged = 0;
        let mut cancelled = 0;
        let mut affected = Vec::new();
        for (&id, share) in &mut self.shares {
            let (p, c) = share.stop_and_purge(&*self.backend, now);
            purged += p;
            cancelled += c;
            affected.push(id);
        }
        self.active_target = None;
        self.publish_generation(
            vec![InvalidationReason::StreamStopped],
            affected,
            now,
            purged,
            cancelled,
        )
    }

    /// Reconciles newly re-enumerated display, Space, lock, consent, and window
    /// state. Publishes a new generation whenever any mapping, scope, or
    /// authority property changed, and immediately stops/purges affected state.
    pub fn reconcile(
        &mut self,
        next_topology: TopologySnapshot,
        tracked_windows: &[TrackedWindowState],
        now: Duration,
    ) -> Option<GenerationChangeEvent> {
        let mut reasons: BTreeSet<InvalidationReason> =
            self.topology.diff(&next_topology).into_iter().collect();
        let locked_now = next_topology.session_locked;
        let consent_changed = next_topology.consent_generation != self.topology.consent_generation;
        let space_changed = next_topology.space != self.topology.space;

        if locked_now {
            self.needs_wake_revalidation = true;
        }
        if self.topology.session_locked && !locked_now {
            // Unlocking never silently restores authority or resumes streams;
            // explicit revalidation is required.
            self.needs_wake_revalidation = true;
            reasons.insert(InvalidationReason::SessionUnlockedNeedsRevalidation);
        }

        let mut purged = 0;
        let mut cancelled = 0;
        let mut affected = BTreeSet::new();
        let topology_changed = !reasons.is_empty();

        // Global lock or consent loss immediately halts and purges every share.
        if locked_now || consent_changed {
            for (&id, share) in &mut self.shares {
                let had_stream = share.stream.is_some();
                let (p, c) = share.stop_and_purge(&*self.backend, now);
                purged += p;
                cancelled += c;
                if consent_changed {
                    share.lost = true;
                }
                if had_stream || p > 0 || c > 0 || consent_changed || !reasons.is_empty() {
                    affected.insert(id);
                }
            }
            if consent_changed {
                self.active_target = None;
            }
            self.topology = next_topology;
            if reasons.is_empty() && purged == 0 && cancelled == 0 {
                return None;
            }
            if reasons.is_empty() {
                reasons.insert(InvalidationReason::SessionLocked);
            }
            return Some(self.publish_generation(
                reasons.into_iter().collect(),
                affected.into_iter().collect(),
                now,
                purged,
                cancelled,
            ));
        }

        // Reconcile every live share against the new topology and window list.
        let consent = next_topology.consent_generation;
        let share_ids: Vec<ShareId> = self.shares.keys().copied().collect();
        for share_id in share_ids {
            let Some(share) = self.shares.get_mut(&share_id) else {
                continue;
            };
            if !share.is_live(consent) {
                continue;
            }
            match share.kind.clone() {
                ShareKind::Window { owner, window_id } => {
                    let Some(window) = tracked_windows.iter().find(|w| w.window_id == window_id)
                    else {
                        let (p, c) = lose_share(
                            share,
                            share_id,
                            &*self.backend,
                            &mut self.active_target,
                            now,
                        );
                        purged += p;
                        cancelled += c;
                        reasons.insert(InvalidationReason::WindowLostOrClosed);
                        affected.insert(share_id);
                        continue;
                    };
                    if window.owner_pid != owner.pid
                        || window.owner_started_at_micros != owner.started_at_micros
                    {
                        let (p, c) = lose_share(
                            share,
                            share_id,
                            &*self.backend,
                            &mut self.active_target,
                            now,
                        );
                        purged += p;
                        cancelled += c;
                        reasons.insert(InvalidationReason::AppLifetimeChanged);
                        affected.insert(share_id);
                        continue;
                    }
                    if !window.on_screen {
                        let (p, c) = lose_share(
                            share,
                            share_id,
                            &*self.backend,
                            &mut self.active_target,
                            now,
                        );
                        purged += p;
                        cancelled += c;
                        reasons.insert(InvalidationReason::WindowLostOrClosed);
                        affected.insert(share_id);
                        continue;
                    }
                    if blocking_sheet(window).is_some() {
                        let (p, c) = lose_share(
                            share,
                            share_id,
                            &*self.backend,
                            &mut self.active_target,
                            now,
                        );
                        purged += p;
                        cancelled += c;
                        reasons.insert(InvalidationReason::AttachedSurfaceChanged);
                        affected.insert(share_id);
                        continue;
                    }
                    if share
                        .tracked_window
                        .as_ref()
                        .is_some_and(|prev| prev.attached_surfaces != window.attached_surfaces)
                    {
                        // Non-blocking attachment (e.g., Popover) invalidates
                        // prior frames/crops and bumps generation without
                        // permanently wedging or stopping the live stream.
                        let (p, c) = share.purge(now);
                        purged += p;
                        cancelled += c;
                        reasons.insert(InvalidationReason::AttachedSurfaceChanged);
                        affected.insert(share_id);
                    }

                    // Check Space membership when known.
                    let off_active_space = window.space_id.is_some_and(|win_space| {
                        let active = &next_topology.space.active_space_by_display;
                        !active.is_empty() && !active.values().any(|&s| s == win_space)
                    });
                    if off_active_space {
                        let (p, c) = lose_share(
                            share,
                            share_id,
                            &*self.backend,
                            &mut self.active_target,
                            now,
                        );
                        purged += p;
                        cancelled += c;
                        reasons.insert(InvalidationReason::ActiveSpaceChanged);
                        affected.insert(share_id);
                        continue;
                    }

                    let Ok(new_boundary) = reconcile_window_for_topology(window, &next_topology)
                    else {
                        let (p, c) = lose_share(
                            share,
                            share_id,
                            &*self.backend,
                            &mut self.active_target,
                            now,
                        );
                        purged += p;
                        cancelled += c;
                        reasons.insert(InvalidationReason::WindowLostOrClosed);
                        affected.insert(share_id);
                        continue;
                    };

                    let mut window_changed = false;
                    if let Some(prev_boundary) = &share.boundary {
                        if prev_boundary.window_frame != new_boundary.window_frame {
                            reasons.insert(InvalidationReason::WindowFrameChanged);
                            window_changed = true;
                        }
                        if prev_boundary.primary_slice_display_id
                            != new_boundary.primary_slice_display_id
                        {
                            reasons.insert(InvalidationReason::WindowMovedAcrossDisplay);
                            window_changed = true;
                        }
                        if prev_boundary.display_ids() != new_boundary.display_ids()
                            || prev_boundary.straddles_boundary != new_boundary.straddles_boundary
                            || prev_boundary.slices != new_boundary.slices
                        {
                            reasons.insert(InvalidationReason::WindowSpanChanged);
                            window_changed = true;
                        }
                    }
                    if window_changed || topology_changed || space_changed {
                        let (p, c) = share.purge(now);
                        purged += p;
                        cancelled += c;
                        affected.insert(share_id);
                    }
                    // Window-only discipline: never switch this share to a
                    // display capture even when it crosses or straddles displays.
                    share.resolved_display_id = Some(new_boundary.primary_slice_display_id);
                    share.boundary = Some(new_boundary);
                    share.tracked_window = Some(window.clone());
                }
                ShareKind::Display { identity } => {
                    match next_topology.find_physical_device(&identity) {
                        Some(display) if display.is_usable() => {
                            let new_id = display.identity.cg_display_id;
                            let prev_id = share.resolved_display_id;
                            let reconnected = prev_id.is_some_and(|old| old != new_id);
                            if reconnected {
                                reasons.insert(InvalidationReason::DisplayReconnected);
                                share.kind = ShareKind::Display {
                                    identity: display.identity.clone(),
                                };
                                share.resolved_display_id = Some(new_id);
                                let (p, c) = share.stop_and_purge(&*self.backend, now);
                                purged += p;
                                cancelled += c;
                                affected.insert(share_id);
                                // Restart only if this share is still the active
                                // primary target and we are not awaiting wake
                                // revalidation.
                                if self.active_target == Some(share_id)
                                    && !self.needs_wake_revalidation
                                {
                                    if let Ok(handle) = self.backend.start_stream(
                                        share_id,
                                        CaptureTarget::Display {
                                            display_id: new_id,
                                            identity: display.identity.clone(),
                                        },
                                        self.budget.active_max_fps,
                                        self.generation + 1,
                                    ) {
                                        share.stream = Some(handle);
                                        share.pacing = StreamPacing::Active {
                                            fps: self.budget.active_max_fps,
                                        };
                                    } else {
                                        share.lost = true;
                                        self.active_target = None;
                                    }
                                }
                            } else if topology_changed {
                                let (p, c) = share.purge(now);
                                purged += p;
                                cancelled += c;
                                affected.insert(share_id);
                            }
                        }
                        _ => {
                            // Disconnected, asleep, or replaced by a different /
                            // unverifiable device at the same index/name/mode.
                            let reason = if let Some(prev_id) = share.resolved_display_id
                                && next_topology.find_by_cg_id(prev_id).is_some()
                            {
                                InvalidationReason::DisplayReplacedOrUnverifiable
                            } else {
                                InvalidationReason::DisplayRemoved
                            };
                            let (p, c) = lose_share(
                                share,
                                share_id,
                                &*self.backend,
                                &mut self.active_target,
                                now,
                            );
                            purged += p;
                            cancelled += c;
                            reasons.insert(reason);
                            affected.insert(share_id);
                        }
                    }
                }
            }
        }

        if reasons.is_empty() {
            self.topology = next_topology;
            return None;
        }

        // Also purge any cached secondary thumbnails on any mapping change.
        for (&id, share) in &mut self.shares {
            if share.secondary_thumbnail.take().is_some() {
                purged += 1;
                affected.insert(id);
            }
        }

        self.topology = next_topology;
        Some(self.publish_generation(
            reasons.into_iter().collect(),
            affected.into_iter().collect(),
            now,
            purged,
            cancelled,
        ))
    }

    /// Explicit revalidation after unlock / wake. Re-checks lock, consent,
    /// physical display identities, and window lifetimes before allowing any
    /// capture or observation again, and always publishes a fresh generation.
    pub fn revalidate_after_wake(
        &mut self,
        fresh_topology: TopologySnapshot,
        tracked_windows: &[TrackedWindowState],
        now: Duration,
    ) -> Result<GenerationChangeEvent, RoutingError> {
        if fresh_topology.session_locked {
            return Err(RoutingError::SessionLocked);
        }
        let consent_changed = fresh_topology.consent_generation != self.topology.consent_generation;
        if consent_changed {
            let _ = self.reconcile(fresh_topology, tracked_windows, now);
            return Err(RoutingError::ConsentRevoked);
        }

        let _ = self.reconcile(fresh_topology, tracked_windows, now);

        // Restart only the currently active live target if still valid. Keep
        // `needs_wake_revalidation == true` until restart succeeds so a failed
        // stream start never re-enables dispatch or thumbnails.
        let consent = self.topology.consent_generation;
        let mut affected = Vec::new();
        if let Some(active_id) = self.active_target {
            let capture_target = self
                .shares
                .get(&active_id)
                .filter(|s| s.is_live(consent))
                .and_then(|s| self.capture_target_for(s).ok());
            if let Some(target) = capture_target {
                if let Some(existing) = self
                    .shares
                    .get_mut(&active_id)
                    .and_then(|share| share.stream.take())
                {
                    self.backend.stop_stream(existing);
                }
                let next_gen = self.generation + 1;
                let handle = self
                    .backend
                    .start_stream(active_id, target, self.budget.active_max_fps, next_gen)
                    .map_err(RoutingError::Backend)?;
                let share = self.shares.get_mut(&active_id).unwrap();
                share.stream = Some(handle);
                share.pacing = StreamPacing::Active {
                    fps: self.budget.active_max_fps,
                };
                share.last_reader_activity = now;
                share.last_change_activity = now;
                affected.push(active_id);
            } else {
                self.active_target = None;
            }
        }
        self.needs_wake_revalidation = false;

        Ok(self.publish_generation(
            vec![InvalidationReason::SessionUnlockedNeedsRevalidation],
            affected,
            now,
            0,
            0,
        ))
    }

    /// Admits one newly captured frame for the active primary share, enforcing
    /// generation match, source isolation (no cross-display leak), freshness,
    /// pixel ceiling, and monotonic presentation timestamps.
    pub fn ingest_frame(
        &mut self,
        share_id: ShareId,
        frame: RawBgraFrame,
        now: Duration,
    ) -> Result<(), RoutingError> {
        self.ensure_unlocked_and_valid()?;
        if self.active_target != Some(share_id) {
            return Err(RoutingError::Invalidated);
        }
        let share = self
            .shares
            .get_mut(&share_id)
            .ok_or(RoutingError::ShareNotFound(share_id))?;
        if share.revoked {
            return Err(RoutingError::ShareRevoked(share_id));
        }
        if share.lost || share.stream.is_none() {
            return Err(RoutingError::ShareLost(share_id));
        }
        if frame.generation != self.generation {
            return Err(RoutingError::Invalidated);
        }
        if frame.width == 0
            || frame.height == 0
            || (frame.width as usize).saturating_mul(frame.height as usize)
                > self.budget.max_source_pixels
            || frame.bgra.len() != frame.width as usize * frame.height as usize * 4
        {
            return Err(RoutingError::SourceMismatch);
        }
        // Strict source isolation: never accept pixels from another window,
        // owner, or display.
        match &share.kind {
            ShareKind::Window { owner, window_id } => {
                if frame.window_id != Some(*window_id) || frame.owner != Some(*owner) {
                    return Err(RoutingError::SourceMismatch);
                }
                if let Some(tracked) = &share.tracked_window
                    && frame.logical_rect != tracked.frame
                {
                    return Err(RoutingError::SourceMismatch);
                }
            }
            ShareKind::Display { .. } => {
                if frame.window_id.is_some() || share.resolved_display_id != Some(frame.display_id)
                {
                    return Err(RoutingError::SourceMismatch);
                }
                if let Some(display) = self.topology.find_by_cg_id(frame.display_id)
                    && frame.logical_rect != display.logical_rect
                {
                    return Err(RoutingError::SourceMismatch);
                }
            }
        }
        if frame.presented < share.watermark || frame.presented > now {
            return Err(RoutingError::FrameStale);
        }
        if now.saturating_sub(frame.presented) > self.budget.max_frame_age {
            share.latest_frame = None;
            return Err(RoutingError::FrameStale);
        }

        if let Some(wake_at) = share.wake_requested_at.take() {
            self.last_wake_latency = Some(now.saturating_sub(wake_at));
        }
        share.watermark = frame.presented;
        share.sequence += 1;
        share.last_change_activity = now;
        share.latest_frame = Some(frame);
        Ok(())
    }

    /// Advances idle timers: expires stale secondary thumbnails, downshifts an
    /// idle active stream, and expires abandoned streams after `idle_expiry`.
    pub fn tick(&mut self, now: Duration) -> Option<GenerationChangeEvent> {
        // Purge expired secondary thumbnails across all shares.
        for share in self.shares.values_mut() {
            if share
                .secondary_thumbnail
                .as_ref()
                .is_some_and(|thumb| now >= thumb.expires_at)
            {
                share.secondary_thumbnail = None;
            }
        }

        let active_id = self.active_target?;
        let consent = self.topology.consent_generation;
        let share = self.shares.get_mut(&active_id)?;
        if !share.is_live(consent) || share.stream.is_none() {
            return None;
        }

        // Expire stale held buffer beyond max_frame_age.
        if share
            .latest_frame
            .as_ref()
            .is_some_and(|frame| now.saturating_sub(frame.presented) > self.budget.max_frame_age)
        {
            share.latest_frame = None;
        }

        // Idle expiry stops and purges abandoned streams.
        if now.saturating_sub(share.last_reader_activity) >= self.budget.idle_expiry {
            let (purged, cancelled) = share.stop_and_purge(&*self.backend, now);
            self.active_target = None;
            return Some(self.publish_generation(
                vec![InvalidationReason::StreamStopped],
                vec![active_id],
                now,
                purged,
                cancelled,
            ));
        }

        // Idle downshift reduces capture rate without dropping the share.
        let idle_for = now
            .saturating_sub(share.last_change_activity)
            .min(now.saturating_sub(share.last_reader_activity));
        if idle_for >= self.budget.idle_downshift_after
            && matches!(share.pacing, StreamPacing::Active { .. })
            && let Some(handle) = share.stream
        {
            let _ = self.backend.set_stream_fps(handle, self.budget.idle_fps);
            share.pacing = StreamPacing::IdleDownshifted {
                fps: self.budget.idle_fps,
            };
        }

        None
    }

    /// Encodes the next bounded preview update for the active primary share,
    /// reusing #175's `sky_cua_capture::regions::Regions` change tracker.
    /// Wakes a downshifted stream back to full rate on reader demand.
    pub fn poll_primary_update(
        &mut self,
        share_id: ShareId,
        request: Request,
        now: Duration,
    ) -> Result<RoutedUpdate, RoutingError> {
        self.ensure_unlocked_and_valid()?;
        let _ = self.tick(now);

        {
            let share = self
                .shares
                .get(&share_id)
                .ok_or(RoutingError::ShareNotFound(share_id))?;
            self.ensure_share_live(share_id, share)?;
        }
        let share = self.shares.get_mut(&share_id).unwrap();
        if self.active_target != Some(share_id) || share.stream.is_none() {
            return Err(RoutingError::StreamExpired);
        }

        // Reader demand restores active rate if downshifted.
        share.last_reader_activity = now;
        if matches!(share.pacing, StreamPacing::IdleDownshifted { .. })
            && let Some(handle) = share.stream
        {
            let _ = self
                .backend
                .set_stream_fps(handle, self.budget.active_max_fps);
            share.pacing = StreamPacing::Active {
                fps: self.budget.active_max_fps,
            };
            share.wake_requested_at = Some(now);
        }

        let Some(frame) = share.latest_frame.clone() else {
            return Err(RoutingError::NoFrameAvailable(Status::Starting));
        };
        let age = now.saturating_sub(frame.presented);
        if age > self.budget.max_frame_age {
            share.latest_frame = None;
            return Err(RoutingError::FrameStale);
        }

        let source = Source {
            revision: Revision {
                generation: self.generation,
                sequence: share.sequence,
            },
            presented: frame.presented,
            width: frame.width,
            height: frame.height,
            bounds: frame.logical_rect.clone(),
        };
        let fence = Arc::clone(&share.encode_fence);
        let expected_fence = fence.load(Ordering::Acquire);
        share.queued_encodes += 1;
        let draft = match share.regions.prepare(source, &frame, request) {
            Ok(draft) => draft,
            Err(fault) => {
                share.queued_encodes = share.queued_encodes.saturating_sub(1);
                return Err(RoutingError::EncodeFailed(format!("{fault:?}")));
            }
        };
        let encoded = draft.encode(|| fence.load(Ordering::Acquire) == expected_fence);
        share.queued_encodes = share.queued_encodes.saturating_sub(1);
        if fence.load(Ordering::Acquire) != expected_fence {
            return Err(RoutingError::Invalidated);
        }
        let encoded = encoded.map_err(|fault| RoutingError::EncodeFailed(format!("{fault:?}")))?;
        let update = share.regions.publish(encoded);
        let overlay = overlay_observation_state(&share.kind, &frame);
        let boundary = share.boundary.clone();
        let pacing = share.pacing;
        self.last_active_frame_age = Some(age);

        Ok(RoutedUpdate {
            share_id,
            generation: self.generation,
            authority: PreviewAuthority::ReadOnlyPrimary,
            overlay,
            boundary,
            pacing,
            frame_age: age,
            update,
        })
    }

    /// Requests an inexpensive, short-lived locator thumbnail on demand for an
    /// explicitly shared secondary display. Never starts a standing stream,
    /// never grants authority, and never silently switches `active_target`.
    pub fn request_secondary_thumbnail(
        &mut self,
        share_id: ShareId,
        now: Duration,
    ) -> Result<SecondaryLocatorThumbnail, RoutingError> {
        self.ensure_unlocked_and_valid()?;
        let _ = self.tick(now);

        let share = self
            .shares
            .get(&share_id)
            .ok_or(RoutingError::ShareNotFound(share_id))?;
        self.ensure_share_live(share_id, share)?;
        let ShareKind::Display { identity } = &share.kind else {
            return Err(RoutingError::NotASecondaryDisplay(share_id));
        };
        if let Some(last) = share.last_thumbnail_request {
            let elapsed = now.saturating_sub(last);
            if elapsed < self.secondary_budget.min_request_interval {
                return Err(RoutingError::RateLimited {
                    retry_after: self.secondary_budget.min_request_interval - elapsed,
                });
            }
        }
        let display = self
            .topology
            .find_physical_device(identity)
            .cloned()
            .ok_or(RoutingError::DisplayUnavailable(identity.cg_display_id))?;
        if !display.is_usable() {
            return Err(RoutingError::DisplayUnavailable(
                display.identity.cg_display_id,
            ));
        }

        let frame = self
            .backend
            .grab_secondary_thumbnail_frame(
                display.identity.cg_display_id,
                &display.identity,
                self.generation,
                now,
            )
            .map_err(RoutingError::Backend)?;
        if frame.generation != self.generation {
            return Err(RoutingError::Invalidated);
        }
        if frame.display_id != display.identity.cg_display_id
            || frame.window_id.is_some()
            || frame.logical_rect != display.logical_rect
        {
            return Err(RoutingError::SourceMismatch);
        }
        if frame.presented > now || now.saturating_sub(frame.presented) > self.budget.max_frame_age
        {
            return Err(RoutingError::FrameStale);
        }

        // Ephemeral Regions tracker: zero standing baseline retained for
        // secondary displays.
        let limits = Limits::model().bounded(
            self.secondary_budget.max_dimensions,
            self.secondary_budget.max_encoded_bytes,
        );
        let mut ephemeral = Regions::new(limits);
        let source = Source {
            revision: Revision {
                generation: self.generation,
                sequence: 1,
            },
            presented: frame.presented,
            width: frame.width,
            height: frame.height,
            bounds: frame.logical_rect.clone(),
        };
        let draft = ephemeral
            .prepare(source, &frame, Request::Thumbnail(None))
            .map_err(|fault| RoutingError::EncodeFailed(format!("{fault:?}")))?;
        let encoded = draft
            .encode(|| true)
            .map_err(|fault| RoutingError::EncodeFailed(format!("{fault:?}")))?;
        let update = ephemeral.publish(encoded);
        let Body::Thumbnail(region) = update.body else {
            return Err(RoutingError::EncodeFailed(
                "expected thumbnail body for secondary locator".into(),
            ));
        };

        let overlay = overlay_observation_state(
            &ShareKind::Display {
                identity: display.identity.clone(),
            },
            &frame,
        );
        let thumbnail = SecondaryLocatorThumbnail {
            share_id,
            display_id: display.identity.cg_display_id,
            display_identity: display.identity,
            generation: self.generation,
            presented: frame.presented,
            issued_at: now,
            expires_at: now + self.secondary_budget.ttl,
            logical_rect: display.logical_rect,
            region,
            authority: PreviewAuthority::LocatorOnly,
            overlay,
        };

        let share = self.shares.get_mut(&share_id).unwrap();
        share.last_thumbnail_request = Some(now);
        share.secondary_thumbnail = Some(thumbnail.clone());
        Ok(thumbnail)
    }

    /// Refuses any capture or thumbnail attempt for a display ID that has not
    /// been explicitly authorized as a share.
    pub fn request_thumbnail_for_display_id(
        &mut self,
        display_id: u32,
        now: Duration,
    ) -> Result<SecondaryLocatorThumbnail, RoutingError> {
        let consent = self.topology.consent_generation;
        let share_id = self
            .shares
            .iter()
            .find_map(|(&id, share)| {
                (share.is_live(consent)
                    && matches!(share.kind, ShareKind::Display { .. })
                    && share.resolved_display_id == Some(display_id))
                .then_some(id)
            })
            .ok_or(RoutingError::UnsharedDisplay(display_id))?;
        self.request_secondary_thumbnail(share_id, now)
    }

    /// Issues a fresh full-resolution observation ticket bound to the current
    /// generation and live geometry for an authorized share.
    pub fn issue_full_resolution_observation(
        &self,
        share_id: ShareId,
        observed_at: Duration,
    ) -> Result<ObservationTicket, RoutingError> {
        self.ensure_unlocked_and_valid()?;
        let share = self
            .shares
            .get(&share_id)
            .ok_or(RoutingError::ShareNotFound(share_id))?;
        self.ensure_share_live(share_id, share)?;
        match &share.kind {
            ShareKind::Window { owner, window_id } => {
                let boundary = share
                    .boundary
                    .as_ref()
                    .ok_or(RoutingError::WindowUnavailable(*window_id))?;
                let display = self
                    .topology
                    .find_by_cg_id(boundary.primary_slice_display_id)
                    .ok_or(RoutingError::DisplayUnavailable(
                        boundary.primary_slice_display_id,
                    ))?;
                Ok(ObservationTicket {
                    view_kind: ViewKind::FullResolutionObservation,
                    share_id,
                    generation: self.generation,
                    consent_generation: self.topology.consent_generation,
                    observed_at,
                    max_age: self.budget.max_frame_age,
                    expires_at: None,
                    display_id: display.identity.cg_display_id,
                    display_identity: display.identity.clone(),
                    target_owner: Some(*owner),
                    target_window_id: Some(*window_id),
                    logical_rect: boundary.window_frame.clone(),
                    whole_px: boundary.capture_pixel_size,
                    is_small_image: false,
                    boundary: Some(boundary.clone()),
                })
            }
            ShareKind::Display { identity } => {
                let display = self
                    .topology
                    .find_physical_device(identity)
                    .ok_or(RoutingError::DisplayUnavailable(identity.cg_display_id))?;
                if !display.is_usable() {
                    return Err(RoutingError::DisplayUnavailable(
                        display.identity.cg_display_id,
                    ));
                }
                Ok(ObservationTicket {
                    view_kind: ViewKind::FullResolutionObservation,
                    share_id,
                    generation: self.generation,
                    consent_generation: self.topology.consent_generation,
                    observed_at,
                    max_age: self.budget.max_frame_age,
                    expires_at: None,
                    display_id: display.identity.cg_display_id,
                    display_identity: display.identity.clone(),
                    target_owner: None,
                    target_window_id: None,
                    logical_rect: display.logical_rect.clone(),
                    whole_px: (display.pixel_size.width, display.pixel_size.height),
                    is_small_image: false,
                    boundary: None,
                })
            }
        }
    }

    /// Validates an observation ticket and source-image coordinate before
    /// input dispatch. Refuses expired secondary views, secondary locator
    /// thumbnails, preview updates, stale small-image coordinates, stale
    /// generations, locked/unrevalidated sessions, unshared displays, clipped
    /// separate-Space halves, and failed live target hit tests.
    pub fn validate_dispatch(
        &self,
        ticket: &ObservationTicket,
        source_pixel: (f64, f64),
        hit_tester: &dyn TargetHitTester,
        now: Duration,
    ) -> Result<ValidatedDispatch, DispatchRefusal> {
        if self.topology.session_locked {
            return Err(DispatchRefusal::SessionLocked);
        }
        if self.needs_wake_revalidation {
            return Err(DispatchRefusal::RevalidationRequired);
        }
        if ticket.consent_generation != self.topology.consent_generation {
            return Err(DispatchRefusal::ConsentChanged);
        }
        match ticket.view_kind {
            ViewKind::SecondaryLocatorThumbnail => {
                if ticket.expires_at.is_some_and(|exp| now >= exp) {
                    return Err(DispatchRefusal::ExpiredSecondaryThumbnail);
                }
                return Err(DispatchRefusal::SecondaryThumbnailRequiresFreshObservation);
            }
            ViewKind::PreviewStreamUpdate => {
                return Err(DispatchRefusal::PreviewNotDispatchable);
            }
            ViewKind::FullResolutionObservation => {}
        }
        if ticket.is_small_image {
            return Err(DispatchRefusal::SmallImageNotDispatchable);
        }

        let Some(share) = self.shares.get(&ticket.share_id) else {
            return Err(DispatchRefusal::ShareUnauthorizedOrRevoked);
        };
        if !share.is_live(self.topology.consent_generation) {
            return Err(DispatchRefusal::ShareUnauthorizedOrRevoked);
        }
        if ticket.generation != self.generation {
            return Err(DispatchRefusal::StaleGeneration {
                ticket: ticket.generation,
                current: self.generation,
            });
        }
        let effective_max_age = ticket.max_age.min(self.budget.max_frame_age);
        if ticket.observed_at > now
            || now.saturating_sub(ticket.observed_at) > effective_max_age
            || ticket.expires_at.is_some_and(|exp| now >= exp)
        {
            return Err(DispatchRefusal::ObservationExpired);
        }

        let (desktop_point, resolved_display_id) = match &share.kind {
            ShareKind::Window { owner, window_id } => {
                if ticket.target_owner != Some(*owner)
                    || ticket.target_window_id != Some(*window_id)
                {
                    return Err(DispatchRefusal::TargetMismatch);
                }
                let boundary = share
                    .boundary
                    .as_ref()
                    .ok_or(DispatchRefusal::TargetMismatch)?;
                if ticket.logical_rect != boundary.window_frame {
                    return Err(DispatchRefusal::TargetMismatch);
                }
                if ticket.whole_px != boundary.capture_pixel_size {
                    return Err(DispatchRefusal::SmallImageNotDispatchable);
                }
                if ticket
                    .boundary
                    .as_ref()
                    .is_some_and(|supplied| supplied != boundary)
                {
                    return Err(DispatchRefusal::TargetMismatch);
                }
                let projected = boundary
                    .project_source_pixel(source_pixel, boundary.capture_pixel_size)
                    .map_err(DispatchRefusal::OutOfBoundsOrClipped)?;
                (projected.desktop, projected.display_id)
            }
            ShareKind::Display { identity } => {
                let display = self
                    .topology
                    .find_physical_device(identity)
                    .ok_or(DispatchRefusal::UnsharedDisplay(ticket.display_id))?;
                if !display.is_usable()
                    || display
                        .identity
                        .same_physical_device(&ticket.display_identity)
                        != DeviceMatch::SameDevice
                    || ticket.logical_rect != display.logical_rect
                {
                    return Err(DispatchRefusal::TargetMismatch);
                }
                let expected_px = (display.pixel_size.width, display.pixel_size.height);
                if ticket.whole_px != expected_px {
                    return Err(DispatchRefusal::SmallImageNotDispatchable);
                }
                let desktop = display
                    .capture_pixel_to_desktop(source_pixel, expected_px)
                    .map_err(DispatchRefusal::OutOfBoundsOrClipped)?;
                (desktop, display.identity.cg_display_id)
            }
        };

        // Live target hit test is mandatory before input dispatch.
        match hit_tester.hit_test(desktop_point) {
            HitTestResult::MatchedWindow {
                display_id,
                owner,
                window_id,
            } => {
                if display_id != resolved_display_id {
                    return Err(DispatchRefusal::UnsharedDisplay(display_id));
                }
                match &share.kind {
                    ShareKind::Window {
                        owner: expected_owner,
                        window_id: expected_window,
                    } => {
                        if owner != *expected_owner || window_id != *expected_window {
                            return Err(DispatchRefusal::WrongTargetWindow {
                                hit_window_id: window_id,
                            });
                        }
                        Ok(ValidatedDispatch {
                            share_id: ticket.share_id,
                            generation: self.generation,
                            display_id,
                            desktop_point,
                            target_window_id: Some(window_id),
                        })
                    }
                    ShareKind::Display { .. } => Ok(ValidatedDispatch {
                        share_id: ticket.share_id,
                        generation: self.generation,
                        display_id,
                        desktop_point,
                        target_window_id: Some(window_id),
                    }),
                }
            }
            HitTestResult::MatchedDisplay { display_id } => {
                if display_id != resolved_display_id {
                    return Err(DispatchRefusal::UnsharedDisplay(display_id));
                }
                if matches!(share.kind, ShareKind::Window { .. }) {
                    return Err(DispatchRefusal::TargetMismatch);
                }
                Ok(ValidatedDispatch {
                    share_id: ticket.share_id,
                    generation: self.generation,
                    display_id,
                    desktop_point,
                    target_window_id: None,
                })
            }
            HitTestResult::OccludedByCover {
                cover_window_id, ..
            } => Err(DispatchRefusal::OccludedByCover { cover_window_id }),
            HitTestResult::WrongTargetWindow { hit_window_id, .. } => {
                Err(DispatchRefusal::WrongTargetWindow { hit_window_id })
            }
            HitTestResult::BlockedBySheet {
                sheet_window_id, ..
            } => Err(DispatchRefusal::BlockedBySheet { sheet_window_id }),
            HitTestResult::UnsharedDisplay { display_id } => {
                Err(DispatchRefusal::UnsharedDisplay(display_id))
            }
            HitTestResult::NoTarget => Err(DispatchRefusal::TargetMismatch),
        }
    }

    fn capture_target_for(&self, share: &ShareState) -> Result<CaptureTarget, RoutingError> {
        match &share.kind {
            ShareKind::Window { owner, window_id } => Ok(CaptureTarget::Window {
                owner: *owner,
                window_id: *window_id,
            }),
            ShareKind::Display { identity } => {
                let display = self
                    .topology
                    .find_physical_device(identity)
                    .ok_or(RoutingError::DisplayUnavailable(identity.cg_display_id))?;
                if !display.is_usable() {
                    return Err(RoutingError::DisplayUnavailable(
                        display.identity.cg_display_id,
                    ));
                }
                Ok(CaptureTarget::Display {
                    display_id: display.identity.cg_display_id,
                    identity: display.identity.clone(),
                })
            }
        }
    }

    fn publish_generation(
        &mut self,
        reasons: Vec<InvalidationReason>,
        affected_shares: Vec<ShareId>,
        now: Duration,
        purged_buffers: usize,
        cancelled_encodes: usize,
    ) -> GenerationChangeEvent {
        let previous_generation = self.generation;
        self.generation += 1;
        // Keep active stream producers synchronized with the published
        // generation so frames delivered after non-terminal transitions
        // (window move, scale change, popover) carry the current generation.
        for share in self.shares.values() {
            if let Some(handle) = share.stream {
                let _ = self.backend.set_stream_generation(handle, self.generation);
            }
        }
        let event = GenerationChangeEvent {
            previous_generation,
            new_generation: self.generation,
            reasons,
            affected_shares,
            topology_fingerprint: self.topology.fingerprint(),
            consent_generation: self.topology.consent_generation,
            session_locked: self.topology.session_locked,
            timestamp_ms: now.as_millis() as u64,
            purged_buffers,
            cancelled_encodes,
        };
        for consumer in &self.consumers {
            consumer.on_generation_change(&event);
        }
        let _ = self.events_tx.send(event.clone());
        event
    }
}

impl<B: CaptureStreamBackend> Drop for PreviewRouter<B> {
    fn drop(&mut self) {
        for share in self.shares.values_mut() {
            if let Some(handle) = share.stream.take() {
                self.backend.stop_stream(handle);
            }
            share.pacing = StreamPacing::Stopped;
            let _ = share.purge(Duration::ZERO);
        }
    }
}

fn lose_share<B: CaptureStreamBackend>(
    share: &mut ShareState,
    share_id: ShareId,
    backend: &B,
    active_target: &mut Option<ShareId>,
    now: Duration,
) -> (usize, usize) {
    share.lost = true;
    if *active_target == Some(share_id) {
        *active_target = None;
    }
    share.stop_and_purge(backend, now)
}

fn blocking_sheet(window: &TrackedWindowState) -> Option<u32> {
    window
        .attached_surfaces
        .iter()
        .find(|surface| {
            matches!(
                surface.kind,
                AttachedSurfaceKind::Sheet | AttachedSurfaceKind::ModalDialog
            )
        })
        .map(|surface| surface.window_id)
}

fn overlay_observation_state(kind: &ShareKind, frame: &RawBgraFrame) -> OverlayObservationState {
    if let Some(probe) = frame.scanout_overlay_probe {
        return OverlayObservationState::IndependentlyObserved {
            visible_in_scanout: probe.visible_in_scanout,
            capture_excluded: probe.capture_excluded,
        };
    }
    match kind {
        ShareKind::Window { .. } => OverlayObservationState::UnknownFromWindowCapture,
        ShareKind::Display { .. } if frame.capture_excluded_overlay => {
            OverlayObservationState::UnknownFromCaptureExcludedDisplay
        }
        ShareKind::Display { .. } => OverlayObservationState::UnknownFromDisplayCapture,
    }
}

fn reconcile_window_for_topology(
    window: &TrackedWindowState,
    topology: &TopologySnapshot,
) -> Result<BoundaryProjection, ProjectionError> {
    let dominant_scale = dominant_display_for_window(
        &window.frame,
        &topology.displays,
        topology.space.separate_spaces,
        window.visible_display_hint,
    )
    .map_or(1.0, |display| display.backing_scale);
    let pixel_w = (window.frame.width * dominant_scale).round().max(1.0) as u32;
    let pixel_h = (window.frame.height * dominant_scale).round().max(1.0) as u32;
    reconcile_window_boundary(
        &window.frame,
        &topology.displays,
        dominant_scale,
        (pixel_w, pixel_h),
        topology.space.separate_spaces,
        window.visible_display_hint,
    )
}
