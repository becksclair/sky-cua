//! The platform-neutral overlay surface host.
//!
//! [`OverlaySurfaceHost`] is the visible-overlay backend shared by every
//! desktop that renders with wgpu: it speaks the host protocol, owns the
//! cursor target state and the motion driver, maps the motion frame onto one
//! surface per output, and drives the renderer. Everything native (surface
//! creation, the frame hand-off, the capture barrier mechanism, system-cursor
//! and pointer-telemetry adapters) sits behind [`SurfacePlatform`].
//!
//! Every render path funnels through [`OverlaySurfaceHost::draw`]. It steps
//! the motion driver once after the first successful acquire, or when the
//! overlay is hidden.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use sky_cua_platform::effect_trace::{Event, record};
use sky_cua_platform::model::{
    AgentCursorBackendKind, AgentCursorState, AgentOverlayHostLifecycleState, DiagnosticEntry,
    GuidanceCommand,
};

use crate::{
    GestureEventTracker, OVERLAY_HOST_PROTOCOL_VERSION, OverlayArrivalCondition,
    OverlayArrivalOutcome, OverlayArrivalWaitReply, OverlayArrivalWaitRequest, OverlayHostMessage,
    OverlayHostMessageKind, OverlayHostReply, OverlayMotionStatus, cursor_asset,
    cursor_motion::{
        CursorMotionDriver, MotionBounds, MotionFrame, MotionGesture, MotionStepInput,
    },
    diagnostic,
    guidance::{
        GuidanceStore, PresentationEnv, ResolvedGuidanceFrame, ScreenDescriptor,
        build_surface_primitives,
    },
    motion::MotionPoint,
    renderer::{
        AcquireWorker, Acquired, CursorImage, SurfaceDrawSpec, SurfaceGuard, WgpuOverlayInstance,
        acquire_frame, acquire_worker::DeviceIdle,
    },
};

mod capabilities;
mod cursor_state;
pub(crate) mod geometry;
mod motion_adapter;
pub(crate) mod platform;
mod presentation;
mod renderer_selection;
mod teardown;

use cursor_state::{
    apply_system_pointer_position, cursor_point, state_needs_system_pointer_update,
};
use geometry::{
    FALLBACK_PX_PER_MM, PointerTrackingBounds, box_reaches_output, translate_to_output_local,
};
use platform::{SurfaceChange, SurfacePlatform, SurfaceSlot};
use presentation::{FrameOutcome, Presentation};
use renderer_selection::SelectedRenderer;
use teardown::PlatformOwner;

/// Upper bound on one held `wait_for_arrival` request.
const MAX_ARRIVAL_WAIT_MS: u64 = 8_000;

/// How often a request that waits for a surface to take its frame looks again.
const PRESENT_POLL: Duration = Duration::from_millis(1);

/// How long a frame waits for its acquire on the worker thread before it is
/// skipped. Only the first frame of a stalled acquire pays it.
const ACQUIRE_WAIT: Duration = Duration::from_millis(50);

/// A cursor publication and its optional committed feedback share a call.
/// Record presentation only on the first surface submitting its glyph.
#[derive(Debug, Default)]
struct ActionFrames {
    sequence: u64,
    pending: Option<u64>,
    resolved: u64,
    needs_tick: bool,
    dropped: u64,
}

impl ActionFrames {
    fn replace(&mut self, call: Option<u64>) {
        if let Some(old) = self.pending
            && Some(old) != call
        {
            record(old, Event::Lost);
            self.resolved = old;
            self.dropped += 1;
        }
        self.pending = call.filter(|id| *id > self.resolved);
    }

    fn presented(&mut self) {
        if let Some(call) = self.pending.take() {
            record(call, Event::Present);
            self.resolved = call;
        }
    }
}

// Field order is drop order: the renderer and the wgpu surfaces go before the
// instance, and all of them before the platform's native surfaces.
#[derive(Debug)]
pub struct OverlaySurfaceHost<P: SurfacePlatform> {
    /// Acquires frames off this thread, when the platform asks for it.
    acquire_worker: Option<AcquireWorker>,
    renderer: SelectedRenderer,
    /// wgpu surfaces, index-aligned with the platform's surfaces.
    surface_guards: Vec<Option<SurfaceGuard>>,
    instance: WgpuOverlayInstance,
    cursor: CursorImage,
    state: Option<AgentCursorState>,
    lifecycle_state: AgentOverlayHostLifecycleState,
    gesture_tracker: GestureEventTracker,
    /// The vehicle-steering motion driver: owns the drawn cursor pose between
    /// frames. `state` is only ever its target.
    motion: CursorMotionDriver,
    /// The driver's latest frame, for `should_animate` and the reply echo.
    last_motion: Option<MotionFrame>,
    frames_submitted: u64,
    last_frame_submission_us: Option<u128>,
    /// Whether visible frames are reaching a surface.
    presentation: Presentation,
    /// Sequence of the latest gesture abandoned before its feedback started.
    /// An arrival wait for it never reports an arrival.
    unplayed_gesture: Option<u64>,
    actions: ActionFrames,
    guidance: GuidanceStore,
    last_guidance: ResolvedGuidanceFrame,
    platform: PlatformOwner<P>,
}

impl<P: SurfacePlatform> OverlaySurfaceHost<P> {
    /// Builds the host around a platform whose surfaces already exist:
    /// creates the wgpu surfaces, waits for the platform to make them
    /// drawable, selects the renderer, and renders the first (hidden) frame.
    pub(crate) fn start(platform: P) -> Result<Self> {
        let cursor = CursorImage::load()?;
        let instance = WgpuOverlayInstance::new();
        let surface_guards = create_surface_guards(&platform, &instance);
        let acquire_worker = if platform.acquires_frames_off_thread() {
            Some(AcquireWorker::spawn()?)
        } else {
            None
        };
        let mut host = Self {
            acquire_worker,
            renderer: SelectedRenderer::Unsupported {
                reason: Some("overlay renderer has not been selected yet".to_string()),
            },
            surface_guards,
            instance,
            cursor,
            state: None,
            lifecycle_state: AgentOverlayHostLifecycleState::BackendInitializing,
            gesture_tracker: GestureEventTracker::default(),
            motion: CursorMotionDriver::new(),
            last_motion: None,
            frames_submitted: 0,
            last_frame_submission_us: None,
            presentation: Presentation::default(),
            unplayed_gesture: None,
            actions: ActionFrames::default(),
            guidance: GuidanceStore::new(),
            last_guidance: ResolvedGuidanceFrame::default(),
            platform: PlatformOwner::new(platform),
        };
        host.platform.prime()?;
        host.select_renderer()?;
        let bounds = host.pointer_tracking_bounds();
        host.platform.start_pointer_tracking(bounds);
        host.render_current()?;
        Ok(host)
    }

    pub(crate) fn handle_message(&mut self, message: OverlayHostMessage) -> OverlayHostReply {
        if message.version != OVERLAY_HOST_PROTOCOL_VERSION {
            return self.reply(
                false,
                vec![diagnostic(
                    "OverlayProtocolVersionMismatch",
                    "Overlay host protocol version mismatch.",
                    Some(format!(
                        "expected={} got={}",
                        OVERLAY_HOST_PROTOCOL_VERSION, message.version
                    )),
                )],
            );
        }

        match message.kind {
            OverlayHostMessageKind::Hello
            | OverlayHostMessageKind::Ping
            | OverlayHostMessageKind::Capabilities => {
                let _ = self.follow_tracked_pointer();
                self.reply(true, Vec::new())
            }
            OverlayHostMessageKind::AnimateGesture => {
                let _ = self.follow_tracked_pointer();
                let (ok, gesture, diagnostics) =
                    crate::validate_gesture_message(message.gesture, &mut self.gesture_tracker);
                if ok && let Some(gesture) = gesture {
                    self.start_feedback(gesture);
                    return self.render_reply_with_diagnostics(diagnostics);
                }
                self.reply(ok, diagnostics)
            }
            OverlayHostMessageKind::WaitForArrival => self.wait_for_arrival(message.arrival_wait),
            OverlayHostMessageKind::Shutdown => {
                let _ = self.guidance.clear_all(Instant::now());
                let _ = self.hide_visible_cursor();
                self.reply(true, Vec::new())
            }
            OverlayHostMessageKind::Guidance => self.handle_guidance(message.guidance),
            OverlayHostMessageKind::SetCursor => {
                if self.platform.backend_kind() == AgentCursorBackendKind::MacosPanel {
                    if let Some(call) = message.sequence {
                        return self.queue_action(call, message);
                    }
                    self.actions.replace(None);
                    self.abandon_gestures();
                }
                self.state = message.state;
                self.sync_stacking_target();
                self.render_reply()
            }
            OverlayHostMessageKind::Hide => self.hide(message.sequence, message.reason),
            OverlayHostMessageKind::Show => {
                if self.platform.backend_kind() == AgentCursorBackendKind::MacosPanel
                    && self.state.as_ref().and_then(cursor_point)
                        != message.state.as_ref().and_then(cursor_point)
                {
                    self.actions.replace(None);
                    self.abandon_gestures();
                }
                self.state = message.state;
                if let Some(state) = self.state.as_mut() {
                    state.visible = true;
                }
                self.sync_stacking_target();
                self.guidance.set_capture_hidden(false, Instant::now());
                self.platform.clear_capture_barrier();
                self.render_reply()
            }
        }
    }

    fn handle_guidance(&mut self, command: Option<GuidanceCommand>) -> OverlayHostReply {
        let Some(command) = command else {
            return self.reply_with_guidance(
                false,
                vec![diagnostic(
                    "GuidanceCommandMissing",
                    "Guidance message did not include a guidance command payload.",
                    None,
                )],
            );
        };
        let now_ms = current_epoch_ms();
        let now = Instant::now();
        let outcome = self.guidance.apply(command, now_ms, now);
        if outcome.changed {
            self.sync_stacking_target();
            if self.platform.backend_kind() == AgentCursorBackendKind::MacosPanel {
                // Never block guidance mutations or clears on Metal drawable acquisition.
                self.actions.needs_tick =
                    !matches!(self.renderer, SelectedRenderer::Unsupported { .. });
                return self.reply_with_guidance(outcome.ok, outcome.diagnostics);
            }
            let mut reply = self.render_reply_with_diagnostics(outcome.diagnostics);
            reply.ok &= outcome.ok;
            reply.guidance_status = Some(self.guidance.status());
            return reply;
        }
        self.reply_with_guidance(outcome.ok, outcome.diagnostics)
    }

    fn reply_with_guidance(&self, ok: bool, diagnostics: Vec<DiagnosticEntry>) -> OverlayHostReply {
        let mut reply = self.reply(ok, diagnostics);
        reply.guidance_status = Some(self.guidance.status());
        reply
    }

    fn start_feedback(&mut self, gesture: sky_cua_platform::model::AgentOverlayGestureEvent) {
        self.motion.start_gesture(MotionGesture {
            kind: gesture.kind,
            points: gesture
                .points
                .iter()
                .map(|point| MotionPoint {
                    x: point.x as f32,
                    y: point.y as f32,
                })
                .collect(),
            space: gesture.coordinate_space,
            duration_ms: gesture.duration_ms,
        });
    }

    /// The socket loop can accept many publications per refresh. Defer the
    /// draw to the next tick, without waiting for Metal on the request path.
    fn queue_action(&mut self, call: u64, message: OverlayHostMessage) -> OverlayHostReply {
        let Some(state) = message.state else {
            return self.reply(false, Vec::new());
        };
        if state.sequence <= self.actions.sequence || !state.visible {
            return self.reply(false, Vec::new());
        }
        // Recheck a changed target promptly, preserving any ongoing stall budget.
        self.actions.needs_tick = !matches!(self.renderer, SelectedRenderer::Unsupported { .. });
        self.actions.sequence = state.sequence;
        if self.actions.pending != Some(call)
            && self.actions.resolved < call
            && cursor_point(&state).is_some()
        {
            record(call, Event::CursorReceive);
        }
        self.actions.replace(cursor_point(&state).map(|_| call));
        self.abandon_gestures();
        self.state = Some(state);
        self.sync_stacking_target();
        if message.gesture.is_some() {
            let (ok, gesture, diagnostics) =
                crate::validate_gesture_message(message.gesture, &mut self.gesture_tracker);
            if let Some(gesture) = gesture {
                self.start_feedback(gesture);
            }
            return self.reply(ok, diagnostics);
        }
        self.reply(true, Vec::new())
    }

    fn sync_stacking_target(&mut self) {
        let guidance_window = self.guidance.unique_target_window_id();
        let _ = self.sync_stacking_target_for(guidance_window.as_deref());
    }

    fn sync_stacking_target_for(&mut self, guidance_window: Option<&str>) -> Option<String> {
        let cursor_visible = self.state.as_ref().is_some_and(|state| state.visible);
        let window_handle = if cursor_visible {
            self.state
                .as_ref()
                .and_then(|state| state.window_handle.as_deref())
                .or(guidance_window)
        } else if guidance_window.is_some() {
            guidance_window
        } else if self.guidance.has_marks() {
            // Multiple visible windows or desktop-scoped marks float at overlay level
            // rather than pinning to an unrelated stale cursor window.
            None
        } else {
            self.state
                .as_ref()
                .and_then(|state| state.window_handle.as_deref())
        };
        self.platform.set_stacking_target(window_handle);
        window_handle.map(str::to_string)
    }

    /// Hides the cursor. A sequence-bearing hide is a capture barrier: the
    /// reply is held until the platform confirms the hidden frame is what a
    /// capture would read, and carries the sequence as `applied_sequence`.
    fn hide(&mut self, sequence: Option<u64>, reason: Option<String>) -> OverlayHostReply {
        if let Some(state) = self.state.as_mut() {
            state.visible = false;
        }
        if sequence.is_some() {
            // Capture barriers must also clear/hide guidance marks on systems
            // without proven #132 pixel-level capture exclusion.
            self.guidance.set_capture_hidden(true, Instant::now());
        }
        // A capture hide freezes the motion driver so the restore resumes
        // from the same pose; a plain hide drops the gesture pipeline and
        // marks the next show cold.
        self.motion.hide(sequence.is_some());
        if sequence.is_none() {
            self.actions.replace(None);
        }
        // With no drawable surface there is nothing to hide and nothing to
        // confirm, so the barrier is not reported as applied.
        let barrier = sequence.filter(|_| self.active_surface_count() > 0);
        if barrier.is_some() {
            self.platform.begin_capture_barrier();
        }
        let mut reply = self.render_reply();
        if barrier.is_some() {
            if !reply.ok {
                // The hidden frame was never committed, so there is nothing
                // to wait for.
                self.platform.clear_capture_barrier();
            } else if let Err(error) = self.platform.wait_for_capture_barrier() {
                reply.ok = false;
                reply.diagnostics.push(diagnostic(
                    "OverlayCaptureBarrierTimeout",
                    "Overlay host capture barrier timed out before the hidden frame was applied.",
                    Some(error.to_string()),
                ));
            } else {
                // Reported only once the barrier holds.
                reply.applied_sequence = barrier;
            }
        }
        if let Some(reason) = reason.filter(|value| !value.trim().is_empty()) {
            reply.diagnostics.push(diagnostic(
                "OverlayCursorHidden",
                "Overlay host hid the cursor.",
                Some(reason),
            ));
        }
        reply
    }

    fn wait_for_arrival(&mut self, wait: Option<OverlayArrivalWaitRequest>) -> OverlayHostReply {
        let Some(wait) = wait else {
            return self.reply(
                false,
                vec![diagnostic(
                    "OverlayArrivalWaitMissing",
                    "WaitForArrival message did not include an arrival wait request.",
                    None,
                )],
            );
        };
        if wait.timeout_ms == 0 || wait.timeout_ms > MAX_ARRIVAL_WAIT_MS {
            return self.reply(
                false,
                vec![diagnostic(
                    "OverlayArrivalWaitInvalid",
                    "WaitForArrival timeout must be within the supported range.",
                    Some(format!(
                        "sequence={} timeout_ms={} max_ms={MAX_ARRIVAL_WAIT_MS}",
                        wait.sequence, wait.timeout_ms
                    )),
                )],
            );
        }

        let deadline = Instant::now() + Duration::from_millis(wait.timeout_ms);
        let outcome = loop {
            match self.arrival_status(wait) {
                ArrivalStatus::Complete(outcome) => break outcome,
                ArrivalStatus::Pending => {}
            }
            if Instant::now() >= deadline {
                break OverlayArrivalOutcome::DeadlineElapsed;
            }
            // Surfaces that stay unable to take a frame (covered, as under
            // the lock screen) cannot prove an arrival. Say so promptly
            // instead of holding input for the whole deadline.
            if self.presentation.wait_exhausted() || self.platform.waiting_for_target() {
                // The service sends its input on this answer, so a gesture
                // still waiting to play has missed its moment.
                self.abandon_gestures();
                break OverlayArrivalOutcome::Unavailable;
            }
            self.tick();
            if let ArrivalStatus::Complete(outcome) = self.arrival_status(wait) {
                break outcome;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break OverlayArrivalOutcome::DeadlineElapsed;
            }
            let pause = self.pointer_tick_interval().min(remaining);
            self.platform.wait(pause);
        };

        let mut diagnostics = Vec::new();
        match outcome {
            OverlayArrivalOutcome::Arrived => {}
            OverlayArrivalOutcome::DeadlineElapsed => diagnostics.push(diagnostic(
                "OverlayArrivalDeadlineElapsed",
                "Overlay host did not reach the requested arrival condition before its deadline.",
                Some(format!("sequence={}", wait.sequence)),
            )),
            OverlayArrivalOutcome::Superseded => diagnostics.push(diagnostic(
                "OverlayArrivalSuperseded",
                "Overlay arrival wait was superseded by a newer cursor action.",
                Some(format!("sequence={}", wait.sequence)),
            )),
            OverlayArrivalOutcome::Unavailable => diagnostics.push(diagnostic(
                "OverlayArrivalUnavailable",
                "Overlay host could not prove the requested arrival condition.",
                Some(format!("sequence={}", wait.sequence)),
            )),
        }
        let mut reply = self.reply(true, diagnostics);
        reply.arrival_wait = Some(OverlayArrivalWaitReply {
            sequence: wait.sequence,
            outcome,
        });
        reply
    }

    fn arrival_status(&self, wait: OverlayArrivalWaitRequest) -> ArrivalStatus {
        if !self.visible_overlay_supported()
            || !self.state.as_ref().is_some_and(|state| state.visible)
        {
            return ArrivalStatus::Complete(OverlayArrivalOutcome::Unavailable);
        }
        if self.presentation.awaiting() {
            // Nothing the driver reports has been shown yet.
            return ArrivalStatus::Pending;
        }
        match wait.condition {
            OverlayArrivalCondition::GestureFeedbackStarted => {
                let highest = self.gesture_tracker.highest_sequence;
                if highest > wait.sequence {
                    ArrivalStatus::Complete(OverlayArrivalOutcome::Superseded)
                } else if highest < wait.sequence
                    // Abandoned unplayed: nothing is pending, but its
                    // feedback never started either.
                    || self.unplayed_gesture == Some(wait.sequence)
                {
                    ArrivalStatus::Complete(OverlayArrivalOutcome::Unavailable)
                } else if self.motion.pending_gesture_feedback() {
                    ArrivalStatus::Pending
                } else {
                    ArrivalStatus::Complete(OverlayArrivalOutcome::Arrived)
                }
            }
            OverlayArrivalCondition::MotionSettled => {
                let Some(state) = self.state.as_ref() else {
                    return ArrivalStatus::Complete(OverlayArrivalOutcome::Unavailable);
                };
                if state.sequence > wait.sequence {
                    ArrivalStatus::Complete(OverlayArrivalOutcome::Superseded)
                } else if state.sequence < wait.sequence {
                    ArrivalStatus::Complete(OverlayArrivalOutcome::Unavailable)
                } else if self.motion_status().is_some_and(|motion| motion.settled) {
                    ArrivalStatus::Complete(OverlayArrivalOutcome::Arrived)
                } else {
                    ArrivalStatus::Pending
                }
            }
        }
    }

    pub(crate) fn tick(&mut self) {
        if let Some(worker) = self.acquire_worker.as_mut() {
            // Ticks run while the overlay is hidden and after the renderer
            // failed closed, when nothing draws, so replaced panels are
            // released here too.
            if !worker.settle() {
                self.platform.release_replaced_surfaces();
            }
        }
        if self.fail_closed_on_late_failure() {
            return;
        }
        let _ = self.guidance.expire(current_epoch_ms(), Instant::now());
        let _ = self.follow_tracked_pointer();
        let should_render = if self.should_animate() {
            true
        } else {
            self.revalidate_guidance_on_tick()
        };
        if should_render {
            let _ = self.render_current();
        }
        // An error can arrive while this tick renders.
        self.fail_closed_on_late_failure();
    }

    /// Re-validates static or reduced-motion guidance marks against live window-server,
    /// Space, owner-PID, lock-screen, and stacking state on the idle tick cadence
    /// without issuing GPU draws when steady.
    fn revalidate_guidance_on_tick(&mut self) -> bool {
        if !self.guidance.has_marks() && self.last_guidance.is_empty() {
            return false;
        }
        let env = self.presentation_env();
        let resolved = self
            .guidance
            .resolve_frame(&env, current_epoch_ms(), Instant::now());
        let visuals_changed =
            !resolved.same_visuals(&self.last_guidance) || self.guidance.needs_present();
        if visuals_changed {
            let _ = self.sync_stacking_target_for(resolved.stacking_window_id.as_deref());
            return true;
        }
        if !resolved.is_empty() {
            let _ = self.sync_stacking_target_for(resolved.stacking_window_id.as_deref());
            if self.platform.maintain_stacking() {
                return true;
            }
        }
        false
    }

    /// Ticks drop render errors, so a late acquire error fails the renderer
    /// closed here, as a request would. Returns whether one did.
    fn fail_closed_on_late_failure(&mut self) -> bool {
        let Some(error) = self
            .acquire_worker
            .as_mut()
            .and_then(AcquireWorker::take_late_failure)
        else {
            return false;
        };
        self.fail_closed(&format!("{error:#}"));
        true
    }

    /// Fails the renderer closed: nothing is presented again, the panels go
    /// off screen, and every later reply reports the reason. Repeating it is
    /// harmless.
    fn fail_closed(&mut self, detail: &str) {
        self.actions.needs_tick = false;
        self.lifecycle_state = AgentOverlayHostLifecycleState::BackendUnsupported;
        // A renderer that already failed closed keeps its reason: from then on
        // `detail` is that same reason coming back out of `draw`, and wrapping
        // it again on every request would grow the reason, and each reply
        // carrying it, without bound.
        if !matches!(self.renderer, SelectedRenderer::Unsupported { .. }) {
            self.renderer = SelectedRenderer::Unsupported {
                reason: Some(format!("overlay render failed closed: {detail}")),
            };
        }
        let _ = self.platform.system_cursor_mut().set_hidden(false);
        self.platform.fail_closed();
    }

    /// Tick cadence matched to the fastest connected display while visible or
    /// animating, so the cursor updates at the panel's refresh rate (e.g.
    /// 4.2 ms on a 240 Hz screen) instead of a fixed 60 Hz; otherwise
    /// `IDLE_TICK_INTERVAL`. The refresh rate is clamped to [60, 240] Hz and
    /// defaults to 60 Hz when no refresh rate is advertised.
    ///
    /// A visible overlay whose surfaces are gone also idles: each tick only
    /// asks whether one can take a frame again, so frames resume within one
    /// idle interval of a surface coming back.
    pub(crate) fn pointer_tick_interval(&self) -> Duration {
        if self.presentation.surfaces_gone() && !self.actions.needs_tick {
            return crate::IDLE_TICK_INTERVAL;
        }
        // Ordering hidden panels in cannot draw a frame. Service AppKit
        // promptly until the first drawable, then resume display cadence.
        if (self.actions.pending.is_some() || self.guidance.needs_present())
            && self.platform.awaiting_order_in()
            && !self.presentation.wait_exhausted()
        {
            return PRESENT_POLL;
        }
        // Reads the platform's geometry snapshot: this is re-derived on every
        // timer fire and must not query the windowing system.
        let max_mhz = (0..self.platform.surface_count())
            .filter_map(|index| self.platform.slot(index).geometry)
            .filter_map(|geometry| geometry.refresh_mhz)
            .max();
        let hz = max_mhz
            .map(|mhz| (f64::from(mhz) / 1000.0).clamp(60.0, 240.0))
            .unwrap_or(60.0);
        let refresh_interval = Duration::from_secs_f64(1.0 / hz);
        let cursor_visible = self.state.as_ref().is_some_and(|state| state.visible);
        tick_interval_for(cursor_visible, self.should_animate(), refresh_interval)
    }

    /// Waits out `duration` between ticks, servicing the platform's native
    /// event loop if it has one.
    pub(crate) fn idle(&mut self, duration: Duration) {
        self.platform.wait(duration);
    }

    /// The platform, for the native event work its own backend wrapper does
    /// between requests.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn platform_mut(&mut self) -> &mut P {
        &mut self.platform
    }

    fn render_reply(&mut self) -> OverlayHostReply {
        self.render_reply_with_diagnostics(Vec::new())
    }

    fn render_reply_with_diagnostics(
        &mut self,
        mut diagnostics: Vec<DiagnosticEntry>,
    ) -> OverlayHostReply {
        match self.render_for_reply() {
            Ok(()) => self.reply(true, diagnostics),
            Err(error) => {
                let detail = error.to_string();
                self.fail_closed(&detail);
                diagnostics.push(diagnostic(
                    "OverlayRenderFailed",
                    "Overlay host failed to render the agent cursor.",
                    Some(detail),
                ));
                self.reply(false, diagnostics)
            }
        }
    }

    /// Renders the frame a reply reports on. The reply's motion echo is what
    /// the service releases physical input on, so it must describe something
    /// a surface has actually shown: while the overlay should be visible but
    /// no surface can take a frame yet, the motion driver is not advanced and
    /// this waits for the first frame that lands, until the surfaces have
    /// been away for `PRESENT_WAIT`. Once that wait has run out it is not
    /// repeated until a frame lands. A missing target skips the wait.
    fn render_for_reply(&mut self) -> Result<()> {
        loop {
            if self.render_current()? != FrameOutcome::AwaitingSurfaces
                || self.presentation.wait_exhausted()
            {
                return Ok(());
            }
            self.platform.wait(PRESENT_POLL);
        }
    }

    fn render_current(&mut self) -> Result<FrameOutcome> {
        let device = DeviceIdle::poll(self.acquire_worker.as_mut());
        self.apply_surface_change(device.as_ref())?;

        if self.open_surface_count() == 0 {
            bail!("overlay surfaces are closed");
        }
        let should_hide_system_cursor = self.visible_overlay_supported()
            && self.state.as_ref().is_some_and(|state| state.visible);
        self.platform
            .system_cursor_mut()
            .set_hidden(should_hide_system_cursor)
            .context("failed to update the system cursor adapter")?;
        let outcome = self.draw(device)?;
        self.actions.needs_tick = false;
        self.presentation.record(outcome, Instant::now());
        if self.presentation.awaiting() {
            // The time until a surface takes a frame again is time nobody
            // saw; it must not integrate into the glide when frames resume.
            self.motion.skip_frame();
        }
        if self.presentation.surfaces_gone() {
            self.abandon_gestures();
        }
        // Synchronous platforms process output events while committing.
        // Report those changes in this frame's reply.
        if self.acquire_worker.is_none() {
            let device = DeviceIdle::poll(self.acquire_worker.as_mut());
            self.apply_surface_change(device.as_ref())?;
        }
        Ok(outcome)
    }

    /// Gives up on gestures the service is no longer holding its input for:
    /// it has stopped waiting for these surfaces and sent the input a gesture
    /// stood for. Feedback that played when the surfaces return would show an
    /// action that is over, on a UI that has moved on; the cursor goes to its
    /// latest target instead.
    fn abandon_gestures(&mut self) {
        if self.motion.abandon_gestures() {
            self.unplayed_gesture = Some(self.gesture_tracker.highest_sequence);
        }
    }

    fn apply_surface_change(&mut self, device: Option<&DeviceIdle>) -> Result<()> {
        match self.platform.take_surface_change(device.is_some()) {
            SurfaceChange::None => {}
            SurfaceChange::CoverageLost => {
                self.lifecycle_state = AgentOverlayHostLifecycleState::BackendUnsupported;
            }
            SurfaceChange::Replaced => {
                anyhow::ensure!(
                    device.is_some(),
                    "surface replaced during frame acquisition"
                );
                // The platform keeps the retired native surfaces alive until
                // their wgpu surfaces and any acquire on them are dropped.
                self.surface_guards = create_surface_guards(&*self.platform, &self.instance);
            }
        }
        Ok(())
    }

    fn hide_visible_cursor(&mut self) -> Result<()> {
        if let Some(state) = self.state.as_mut() {
            state.visible = false;
        }
        self.render_current().map(|_| ())
    }

    fn follow_tracked_pointer(&mut self) -> Result<()> {
        if !self.state.as_ref().is_some_and(|state| state.visible) {
            return Ok(());
        }
        let Some(position) = self.platform.latest_pointer_position() else {
            return Ok(());
        };
        let Some(state) = self.state.as_mut() else {
            return Ok(());
        };
        if !state_needs_system_pointer_update(state, position) {
            return Ok(());
        }
        apply_system_pointer_position(state, position);
        self.render_current().map(|_| ())
    }

    fn reply(&self, ok: bool, mut diagnostics: Vec<DiagnosticEntry>) -> OverlayHostReply {
        if self.actions.dropped > 0 {
            diagnostics.push(diagnostic(
                "OverlayFramesDropped",
                "Cursor targets replaced before presentation.",
                Some(format!("count={}", self.actions.dropped)),
            ));
        }
        OverlayHostReply {
            version: OVERLAY_HOST_PROTOCOL_VERSION,
            ok,
            capabilities: Some(self.capabilities()),
            lifecycle_state: Some(self.lifecycle_state),
            applied_sequence: None,
            state: self.state.clone(),
            motion: self.motion_status(),
            arrival_wait: None,
            guidance_status: self.guidance.has_marks().then(|| self.guidance.status()),
            diagnostics,
        }
    }

    fn presentation_env(&self) -> PresentationEnv {
        let mut screens = Vec::new();
        for index in 0..self.platform.surface_count() {
            let slot = self.platform.slot(index);
            if !slot.active() {
                continue;
            }
            if let Some(screen_id) = self.platform.surface_screen_id(index) {
                let (origin_x, origin_y, width, height) = match slot.geometry {
                    Some(geom) => {
                        let (w, h) = geom
                            .logical_size
                            .unwrap_or((slot.width as i32, slot.height as i32));
                        (
                            f64::from(geom.position.0),
                            f64::from(geom.position.1),
                            f64::from(w),
                            f64::from(h),
                        )
                    }
                    None => (0.0, 0.0, f64::from(slot.width), f64::from(slot.height)),
                };
                screens.push(ScreenDescriptor {
                    screen_id,
                    origin_x,
                    origin_y,
                    width,
                    height,
                });
            }
        }
        let mut live_targets = std::collections::HashMap::new();
        if self.guidance.has_marks() {
            for wid in self.guidance.referenced_window_ids() {
                if let Some(live) = self.platform.target_live_state(&wid) {
                    live_targets.insert(wid, live);
                }
            }
        }
        PresentationEnv {
            capture_exclusion_proven: self.platform.excluded_from_capture(),
            safe_capture_barrier: true,
            screen_locked: self.platform.screen_locked(),
            screens,
            live_targets,
        }
    }

    fn draw(&mut self, device: Option<DeviceIdle>) -> Result<FrameOutcome> {
        let now_ms = current_epoch_ms();
        let now = Instant::now();
        if device.is_some() && matches!(self.renderer, SelectedRenderer::Wgpu(..)) {
            self.ensure_wgpu_output_coverage()
                .context("wgpu output coverage changed before rendering")?;
        }
        let env = self.presentation_env();
        let resolved_guidance = self.guidance.resolve_frame(&env, now_ms, now);
        let cursor_visible = self.state.as_ref().is_some_and(|state| state.visible);
        let guidance_visible = !resolved_guidance.is_empty();
        let surface_visible = cursor_visible || guidance_visible;
        let active_stacking_target =
            self.sync_stacking_target_for(resolved_guidance.stacking_window_id.as_deref());
        // A renderer that failed closed presents nothing, so the platform is
        // not asked to bring its surfaces on screen for it.
        if let SelectedRenderer::Unsupported { reason } = &self.renderer {
            bail!(
                "{}",
                reason
                    .as_deref()
                    .unwrap_or("overlay renderer is unsupported")
            );
        }
        let presenting = self.platform.begin_frame(surface_visible);
        if device.is_some() {
            self.platform.release_replaced_surfaces();
        }
        if let Some(error) = self
            .acquire_worker
            .as_ref()
            .and_then(AcquireWorker::late_failure)
        {
            let error = anyhow!("{error:#}");
            self.platform.finish_frame(false)?;
            return Err(error);
        }
        let frame_started = Instant::now();
        let mut motion_frame = None;
        let draw_result = if let Some(idle) = device.filter(|_| presenting) {
            self.draw_surfaces(
                idle,
                now_ms,
                cursor_visible,
                active_stacking_target.as_deref(),
                &resolved_guidance,
                &mut motion_frame,
            )
        } else {
            Ok(())
        };
        let outcome = if let Some(frame) = motion_frame {
            self.last_motion = Some(frame);
            self.last_frame_submission_us = Some(frame_started.elapsed().as_micros());
            self.frames_submitted = self.frames_submitted.saturating_add(1);
            self.guidance
                .record_presented(&resolved_guidance, Instant::now());
            self.last_guidance = resolved_guidance;
            FrameOutcome::Presented
        } else if !surface_visible && draw_result.is_ok() {
            self.last_motion = Some(self.step_motion(now_ms, false));
            self.guidance
                .record_presented(&resolved_guidance, Instant::now());
            self.last_guidance = resolved_guidance;
            FrameOutcome::NothingToShow
        } else if self.platform.waiting_for_target() {
            self.last_guidance.animating = resolved_guidance.animating;
            FrameOutcome::AwaitingTarget
        } else {
            self.last_guidance.animating = resolved_guidance.animating;
            FrameOutcome::AwaitingSurfaces
        };

        let finish_result = self
            .platform
            .finish_frame(outcome == FrameOutcome::Presented);
        draw_result?;
        finish_result?;
        Ok(outcome)
    }

    fn draw_surfaces(
        &mut self,
        _idle: DeviceIdle,
        now_ms: u64,
        cursor_visible: bool,
        active_stacking_target: Option<&str>,
        guidance_frame: &ResolvedGuidanceFrame,
        motion_frame: &mut Option<MotionFrame>,
    ) -> Result<()> {
        let glow_active = self.glow_active();
        let guidance_reduced_motion = self.guidance.reduced_motion();
        let guidance_shares_stacking = guidance_frame.stacking_window_id.is_some()
            && guidance_frame.stacking_window_id.as_deref() == active_stacking_target;
        for index in 0..self.platform.surface_count() {
            let slot = self.platform.slot(index);
            if !slot.active() {
                continue;
            }
            let Some(guard) = self.surface_guards[index].as_mut() else {
                continue;
            };
            let width = slot.width.max(1);
            let height = slot.height.max(1);
            // Per-output buffer scale keeps the overlay sharp on HiDPI outputs.
            let render_scale = slot.geometry.map_or(1.0, |geometry| geometry.render_scale);
            self.platform
                .prepare_surface(index, width, height, render_scale);
            let surface_screen_id = self.platform.surface_screen_id(index);
            let guidance = if !guidance_frame.is_empty()
                && (!guidance_shares_stacking || self.platform.shows_cursor_on(index))
            {
                build_surface_primitives(
                    guidance_frame,
                    slot.geometry,
                    surface_screen_id.as_deref(),
                    width,
                    height,
                    render_scale,
                )
            } else {
                Vec::new()
            };
            let mut spec = SurfaceDrawSpec {
                width,
                height,
                cursor: None,
                effect: None,
                glow_active,
                px_per_mm: slot
                    .geometry
                    .map_or(FALLBACK_PX_PER_MM, |geometry| geometry.px_per_mm),
                render_scale,
                cursor_rotation_deg: 0.0,
                cursor_cloud_alpha: 0.0,
                guidance,
                guidance_reduced_motion,
            };

            let SelectedRenderer::Wgpu(renderer, _) = &self.renderer else {
                unreachable!("draw checks that the renderer is active");
            };
            let target = renderer.prepare_acquire(index, guard, &spec);
            let frame = match self.acquire_worker.as_mut() {
                Some(worker) => match worker.acquire(renderer.device(), target, ACQUIRE_WAIT)? {
                    Acquired::Done(frame) => frame,
                    // The worker still holds the device fence.
                    Acquired::Pending => break,
                },
                None => acquire_frame(renderer.device(), &target)?,
            };
            let Some(frame) = frame else {
                continue;
            };

            // Use one desktop-logical motion step for all surfaces that take
            // this frame, including a cursor or gesture that spans displays.
            let motion =
                motion_frame.get_or_insert_with(|| self.step_motion(now_ms, cursor_visible));
            if self.platform.shows_cursor_on(index) {
                spec.cursor = motion
                    .pos
                    .filter(|_| cursor_visible)
                    .and_then(|pos| self.cursor_for_surface(index, pos, motion.space.as_ref()));
                spec.effect = self.feedback_scene_for_surface(index, motion);
            }
            spec.cursor_rotation_deg = motion.rotation_deg;
            spec.cursor_cloud_alpha = motion.cloud_alpha;

            let SelectedRenderer::Wgpu(renderer, _) = &mut self.renderer else {
                unreachable!("the renderer just acquired a frame");
            };
            let hotspot = spec.cursor.as_ref().is_some_and(|p| {
                (0.0..f64::from(width)).contains(&p.x) && (0.0..f64::from(height)).contains(&p.y)
            });
            if hotspot && let Some(call) = self.actions.pending {
                record(call, Event::CursorDraw);
            }
            renderer.present(frame, &spec);
            if hotspot {
                self.actions.presented();
            }
        }
        Ok(())
    }

    fn step_motion(&mut self, now_ms: u64, visible: bool) -> MotionFrame {
        let target = self
            .state
            .as_ref()
            .filter(|state| state.visible)
            .and_then(|state| {
                let point = state.native_point.as_ref().or(state.model_point.as_ref())?;
                let (x, y) = cursor_point(state)?;
                Some((x, y, point.coordinate_space.clone()))
            });
        let bounds_space = self
            .motion
            .upcoming_space(target.as_ref().map(|(_, _, space)| space.clone()));
        let bounds = self.motion_bounds(bounds_space.as_ref());
        let input = MotionStepInput {
            now: Instant::now(),
            now_ms,
            visible,
            target,
            bounds,
        };
        if self.platform.backend_kind() == AgentCursorBackendKind::MacosPanel {
            self.motion.snap(input)
        } else {
            self.motion.step(input)
        }
    }

    fn should_animate(&self) -> bool {
        // The driver keeps `animating` true while the mover is unsettled, a
        // gesture is pending arrival or playing feedback, or the cloud is
        // mid-bloom; pending gestures have no epoch expiry, so no duration
        // reaper may run here.
        self.actions.needs_tick
            || self.guidance.needs_present()
            || self.last_guidance.animating
            || self
                .last_motion
                .as_ref()
                .is_some_and(|frame| frame.animating)
            || self.glow_active()
            // A new display can break full coverage while an acquire holds
            // the old surfaces. Keep ticking the visible cursor so it can
            // bind the replacements without waiting for another command.
            || (self.platform.surface_replacement_pending()
                && self.lifecycle_state == AgentOverlayHostLifecycleState::BackendReady
                && (self.state.as_ref().is_some_and(|state| state.visible)
                    || self.guidance.has_marks()))
    }

    /// The agent-in-control lease: a visible overlay state on a renderer that
    /// actually presents a visible overlay at full coverage. This is the desktop
    /// analogue of Android's `glowActive` and gates the ambient edge glow and
    /// inward waves. Deliberately distinct from per-surface cursor presence so
    /// the glow does not light merely because a one-shot effect is present.
    fn glow_active(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| state.visible && self.visible_overlay_supported())
    }

    fn first_active_surface_index(&self) -> Option<usize> {
        (0..self.platform.surface_count()).find(|index| self.platform.slot(*index).active())
    }

    fn open_surface_count(&self) -> usize {
        (0..self.platform.surface_count())
            .filter(|index| self.platform.slot(*index).open)
            .count()
    }

    fn active_surface_count(&self) -> usize {
        (0..self.platform.surface_count())
            .filter(|index| self.platform.slot(*index).active())
            .count()
    }

    /// The structured motion echo for replies: where the vehicle-steered
    /// glyph actually is, so clients can assert glide behavior from fields
    /// instead of prose. `None` until the mover has ever been placed.
    fn motion_status(&self) -> Option<OverlayMotionStatus> {
        let frame = self.last_motion.as_ref()?;
        let pos = frame.pos?;
        Some(OverlayMotionStatus {
            x: f64::from(pos.x),
            y: f64::from(pos.y),
            heading_deg: f64::from(frame.heading_deg),
            speed: f64::from(frame.speed),
            // While no surface has taken the latest frame, the pose is one
            // nobody was shown (it may predate a hide), so it is not reported
            // as an arrival.
            settled: frame.settled
                && !self.presentation.awaiting()
                && self.actions.pending.is_none(),
            pending_gesture_feedback: self.motion.pending_gesture_feedback()
                || self.presentation.awaiting(),
        })
    }
}

/// One wgpu surface per platform surface, index-aligned. A surface whose
/// handles or wgpu surface cannot be created is `None`, which the coverage
/// check reports instead of drawing a partial overlay.
fn create_surface_guards<P: SurfacePlatform>(
    platform: &P,
    instance: &WgpuOverlayInstance,
) -> Vec<Option<SurfaceGuard>> {
    (0..platform.surface_count())
        .map(|index| {
            let created = platform.raw_handles(index).and_then(|(display, window)| {
                SurfaceGuard::from_raw_handles(instance, display, window)
            });
            match created {
                Ok(guard) => Some(guard),
                Err(error) => {
                    eprintln!("sky-cua overlay: failed to create wgpu surface {index}: {error:#}");
                    None
                }
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
enum ArrivalStatus {
    Pending,
    Complete(OverlayArrivalOutcome),
}

/// The event-loop tick period: the display refresh period while the overlay
/// is visible or the motion driver is animating, otherwise the idle period.
pub(crate) fn tick_interval_for(
    visible: bool,
    animating: bool,
    refresh_interval: Duration,
) -> Duration {
    if visible || animating {
        refresh_interval
    } else {
        crate::IDLE_TICK_INTERVAL
    }
}

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use crate::{
        cursor_asset,
        renderer::{CursorImage, draw_cursor_asset},
    };

    #[test]
    fn only_the_last_pending_call_is_counted_as_presented_once() {
        let mut frames = super::ActionFrames::default();
        for call in 1..=64 {
            frames.replace(Some(call));
        }
        assert_eq!(frames.dropped, 63);
        assert_eq!(frames.pending, Some(64));
        frames.presented();
        frames.replace(Some(64)); // Completion feedback for the same action.
        assert_eq!(frames.pending, None);
        assert_eq!(frames.resolved, 64);
        frames.replace(Some(65));
        frames.replace(None); // A hide withdraws the pending target.
        frames.presented();
        assert_eq!(frames.dropped, 64);
        assert_eq!(frames.resolved, 65);
        frames.replace(Some(65)); // Late feedback cannot undo the loss.
        assert_eq!(frames.pending, None);
        frames.replace(Some(0)); // An inherited point has no publication.
        assert_eq!(frames.pending, None);
    }

    #[test]
    fn tick_interval_is_refresh_rate_while_visible_or_animating_and_idle_otherwise() {
        let refresh = std::time::Duration::from_micros(4_167); // 240 Hz
        assert_eq!(super::tick_interval_for(true, false, refresh), refresh);
        assert_eq!(super::tick_interval_for(false, true, refresh), refresh);
        assert_eq!(super::tick_interval_for(true, true, refresh), refresh);
        assert_eq!(
            super::tick_interval_for(false, false, refresh),
            crate::IDLE_TICK_INTERVAL
        );
        assert!(crate::IDLE_TICK_INTERVAL >= std::time::Duration::from_millis(50));
    }

    #[test]
    fn cursor_asset_draw_keeps_background_fully_transparent() {
        let cursor = CursorImage::load().expect("load cursor");
        let mut canvas = vec![0_u8; (cursor.width * cursor.height * 4) as usize];

        draw_cursor_asset(&mut canvas, cursor.width, cursor.height, &cursor, 0, 0);

        // Top-left corner stays transparent (it is now smoke margin); the
        // hotspot lands on the opaque body. The texture covers the glyph
        // footprint plus margin, so the scale divides by the FOOTPRINT width and
        // the hotspot is the footprint hotspot.
        let corner_alpha = canvas[3];
        let texture_scale = cursor.width / cursor_asset::AGENT_CURSOR_FOOTPRINT_WIDTH;
        let hotspot_x = cursor_asset::AGENT_CURSOR_FOOTPRINT_HOTSPOT_X as u32 * texture_scale;
        let hotspot_y = cursor_asset::AGENT_CURSOR_FOOTPRINT_HOTSPOT_Y as u32 * texture_scale;
        let hotspot_offset = ((hotspot_y * cursor.width + hotspot_x) * 4) as usize;
        assert_eq!(corner_alpha, 0);
        assert!(canvas[hotspot_offset + 3] > 0);
    }
}
