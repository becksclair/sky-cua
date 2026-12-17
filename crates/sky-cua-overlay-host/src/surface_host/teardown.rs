//! Host teardown while a frame acquire may still be running.
//!
//! The acquire reads its surface's native window from the worker thread, and
//! a windowing system can hold it for longer than shutdown may take. Teardown
//! therefore neither waits for it nor releases the windows under it.

use std::{
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
};

use super::{OverlaySurfaceHost, platform::SurfacePlatform};
use crate::renderer::AcquireWorker;

/// Owns the platform and drops it, unless an acquire outlives the host.
#[derive(Debug)]
pub(super) struct PlatformOwner<P> {
    platform: ManuallyDrop<P>,
    leak: bool,
}

impl<P> PlatformOwner<P> {
    pub(super) fn new(platform: P) -> Self {
        Self {
            platform: ManuallyDrop::new(platform),
            leak: false,
        }
    }
}

impl<P> Deref for PlatformOwner<P> {
    type Target = P;

    fn deref(&self) -> &P {
        &self.platform
    }
}

impl<P> DerefMut for PlatformOwner<P> {
    fn deref_mut(&mut self) -> &mut P {
        &mut self.platform
    }
}

impl<P> Drop for PlatformOwner<P> {
    fn drop(&mut self) {
        if !self.leak {
            // SAFETY: this is the only place that drops the platform, and
            // nothing can use it afterwards.
            unsafe { ManuallyDrop::drop(&mut self.platform) };
        }
    }
}

/// Runs before the fields drop. Only a host that has shown the overlay can
/// have an acquire running, and such a host is dropped as its process exits,
/// so the leaked platform, with its current and replaced windows, lasts only
/// until then. The worker does not hold up the exit: nothing joins it, and
/// dropping its handle ends it after the acquire.
impl<P: SurfacePlatform> Drop for OverlaySurfaceHost<P> {
    fn drop(&mut self) {
        if self
            .acquire_worker
            .as_mut()
            .is_some_and(AcquireWorker::settle)
        {
            // A leaked platform does not run the drop that would take its
            // surfaces off screen.
            self.platform.fail_closed();
            self.platform.leak = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
        rc::Rc,
        time::Duration,
    };

    use anyhow::Result;
    use sky_cua_platform::model::{
        AgentCursorBackendKind, AgentCursorState, AgentOverlayHostLifecycleState,
    };

    use super::*;
    use crate::{
        GestureEventTracker,
        cursor_motion::CursorMotionDriver,
        renderer::{CursorImage, WgpuOverlayInstance},
        surface_host::{
            geometry::PointerTrackingBounds,
            platform::{PointerTrackingInfo, RendererRequest, SurfaceChange, SurfaceSlot},
            presentation::Presentation,
            renderer_selection::SelectedRenderer,
        },
        system_cursor::{SystemCursorAdapter, SystemPointerPosition},
    };

    /// Records native surface replacement and teardown without opening windows.
    #[derive(Debug)]
    struct FakePlatform {
        calls: Rc<RefCell<Vec<&'static str>>>,
        replaced: bool,
        stacking_target: Rc<RefCell<Option<String>>>,
        system_cursor: SystemCursorAdapter,
        screen_locked: Cell<bool>,
        live_targets: RefCell<HashMap<String, crate::guidance::TargetLiveState>>,
        maintain_stacking_calls: Cell<usize>,
        render_attempts: Cell<usize>,
    }

    impl Drop for FakePlatform {
        fn drop(&mut self) {
            self.calls.borrow_mut().push("released");
        }
    }

    impl SurfacePlatform for FakePlatform {
        fn fail_closed(&mut self) {
            self.calls.borrow_mut().push("off screen");
        }

        fn system_cursor(&self) -> &SystemCursorAdapter {
            &self.system_cursor
        }

        fn system_cursor_mut(&mut self) -> &mut SystemCursorAdapter {
            &mut self.system_cursor
        }

        fn backend_kind(&self) -> AgentCursorBackendKind {
            AgentCursorBackendKind::MacosPanel
        }

        fn describe(&self, open_surfaces: usize) -> String {
            format!("fake macOS panel ({open_surfaces} surface(s))")
        }

        fn surface_count(&self) -> usize {
            0
        }

        fn slot(&self, _index: usize) -> SurfaceSlot {
            unreachable!()
        }

        fn advertised_output_count(&self) -> usize {
            0
        }

        fn set_stacking_target(&mut self, window_handle: Option<&str>) {
            *self.stacking_target.borrow_mut() = window_handle.map(str::to_string);
        }

        fn maintain_stacking(&mut self) -> bool {
            self.maintain_stacking_calls
                .set(self.maintain_stacking_calls.get() + 1);
            false
        }

        fn screen_locked(&self) -> bool {
            self.screen_locked.get()
        }

        fn target_live_state(&self, window_id: &str) -> Option<crate::guidance::TargetLiveState> {
            self.live_targets.borrow().get(window_id).cloned()
        }

        fn excluded_from_capture(&self) -> bool {
            true
        }

        fn raw_handles(
            &self,
            _index: usize,
        ) -> Result<(wgpu::rwh::RawDisplayHandle, wgpu::rwh::RawWindowHandle)> {
            unreachable!()
        }

        fn requested_renderer(&self) -> RendererRequest {
            unreachable!()
        }

        fn prime(&mut self) -> Result<()> {
            unreachable!()
        }

        fn take_surface_change(&mut self, can_rebuild_wgpu_surfaces: bool) -> SurfaceChange {
            self.render_attempts.set(self.render_attempts.get() + 1);
            if can_rebuild_wgpu_surfaces && std::mem::take(&mut self.replaced) {
                self.calls.borrow_mut().push("rebound");
                SurfaceChange::Replaced
            } else {
                SurfaceChange::None
            }
        }

        fn surface_replacement_pending(&self) -> bool {
            self.replaced
        }

        fn begin_frame(&mut self, _visible: bool) -> bool {
            unreachable!()
        }

        fn prepare_surface(&mut self, _: usize, _: u32, _: u32, _: f32) {
            unreachable!()
        }

        fn finish_frame(&mut self, _presented: bool) -> Result<()> {
            unreachable!()
        }

        fn begin_capture_barrier(&mut self) {
            unreachable!()
        }

        fn wait_for_capture_barrier(&mut self) -> Result<()> {
            unreachable!()
        }

        fn clear_capture_barrier(&mut self) {
            unreachable!()
        }

        fn start_pointer_tracking(&mut self, _bounds: Option<PointerTrackingBounds>) {
            unreachable!()
        }

        fn pointer_tracking(&self) -> PointerTrackingInfo<'_> {
            PointerTrackingInfo {
                backend: sky_cua_platform::model::AgentCursorPointerTrackingBackendKind::None,
                exact: false,
                reason: None,
            }
        }

        fn latest_pointer_position(&mut self) -> Option<SystemPointerPosition> {
            None
        }

        fn wait(&mut self, _duration: Duration) {
            unreachable!()
        }
    }

    fn test_host(acquire_worker: Option<AcquireWorker>) -> OverlaySurfaceHost<FakePlatform> {
        OverlaySurfaceHost {
            acquire_worker,
            renderer: SelectedRenderer::Unsupported { reason: None },
            surface_guards: Vec::new(),
            instance: WgpuOverlayInstance::new(),
            cursor: CursorImage::load().expect("load cursor"),
            state: None,
            lifecycle_state: AgentOverlayHostLifecycleState::BackendReady,
            gesture_tracker: GestureEventTracker::default(),
            motion: CursorMotionDriver::new(),
            last_motion: None,
            frames_submitted: 0,
            last_frame_submission_us: None,
            presentation: Presentation::default(),
            unplayed_gesture: None,
            actions: Default::default(),
            guidance: crate::guidance::GuidanceStore::new(),
            last_guidance: crate::guidance::ResolvedGuidanceFrame::default(),
            platform: PlatformOwner::new(FakePlatform {
                calls: Rc::default(),
                replaced: false,
                stacking_target: Rc::default(),
                system_cursor: SystemCursorAdapter::unsupported_with_backend(
                    sky_cua_platform::model::AgentCursorSystemCursorBackendKind::MacosNative,
                    "fake test platform",
                ),
                screen_locked: Cell::new(false),
                live_targets: RefCell::new(HashMap::new()),
                maintain_stacking_calls: Cell::new(0),
                render_attempts: Cell::new(0),
            }),
        }
    }

    fn tear_down(acquire_worker: Option<AcquireWorker>) -> Vec<&'static str> {
        let host = test_host(acquire_worker);
        let calls = Rc::clone(&host.platform.calls);
        drop(host);
        calls.take()
    }

    #[test]
    fn a_resting_visible_cursor_rebinds_replaced_panels_after_acquire() {
        let (worker, running) = AcquireWorker::with_running_acquire();
        let mut host = test_host(Some(worker));
        host.platform.replaced = true;
        host.state = Some(AgentCursorState {
            visible: true,
            sequence: 1,
            model_point: None,
            native_point: None,
            snapshot_id: None,
            window_handle: None,
            source_action: None,
            updated_at_ms: 1,
        });
        assert!(!host.glow_active());
        host.tick();
        assert!(host.platform.calls.borrow().is_empty());
        drop(running);
        host.tick();
        assert_eq!(*host.platform.calls.borrow(), ["rebound"]);
        assert!(!host.should_animate());

        host.platform.replaced = true;
        host.state.as_mut().unwrap().visible = false;
        host.tick();
        host.state.as_mut().unwrap().visible = true;
        host.lifecycle_state = AgentOverlayHostLifecycleState::BackendUnsupported;
        host.tick();
        assert_eq!(*host.platform.calls.borrow(), ["rebound"]);
    }

    #[test]
    fn a_running_acquire_keeps_the_native_windows_past_teardown() {
        let (worker, _running) = AcquireWorker::with_running_acquire();
        assert_eq!(tear_down(Some(worker)), ["off screen"]);
    }

    #[test]
    fn teardown_releases_the_platform_when_no_acquire_is_running() {
        let (worker, running) = AcquireWorker::with_running_acquire();
        drop(running);
        assert_eq!(tear_down(Some(worker)), ["released"]);
        // A platform that acquires on the host's own thread.
        assert_eq!(tear_down(None), ["released"]);
    }

    #[test]
    fn stalled_renderer_never_blocks_guidance_updates_stop_or_clear() {
        use sky_cua_platform::model::{
            GuidanceAnchor, GuidanceAuthority, GuidanceClearReason, GuidanceCommand,
            GuidanceInvalidationEvent, GuidanceMarkGeometry, GuidanceMarkSpec, GuidanceRect,
            GuidanceScope, GuidanceTargetRef, GuidanceTone, Point2,
        };
        use std::time::Instant;

        let (worker, _stalled_acquire) = AcquireWorker::with_running_acquire();
        let mut host = test_host(Some(worker));

        // Measure rapid guidance commands + stop/clear while Metal acquire is completely stalled.
        let started = Instant::now();
        for i in 0..10_u32 {
            let reply = host.handle_message(crate::OverlayHostMessage::guidance_command(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(GuidanceMarkSpec {
                        id: format!("g-{i}"),
                        scope: GuidanceScope {
                            session_id: "sess-stalled".to_string(),
                            generation: 1,
                            target: GuidanceTargetRef {
                                window_id: Some("4242".to_string()),
                                control_id: None,
                                target_revision: Some(1),
                                owner_pid: Some(777),
                            },
                            screen_id: None,
                        },
                        anchor: GuidanceAnchor::DesktopLogical,
                        geometry: GuidanceMarkGeometry::Point {
                            position: Point2 {
                                x: f64::from(i) * 10.0,
                                y: 50.0,
                            },
                            radius_px: Some(8.0),
                        },
                        tone: GuidanceTone::Guide,
                        ttl_ms: Some(10_000),
                        reduced_motion: Some(true),
                        require_capture_exclusion: false,
                        authority: GuidanceAuthority::GuideOnly,
                    }),
                },
            ));
            assert!(reply.ok);
        }

        // Pending decision mark created and then stopped while renderer is stalled.
        let pending = host.handle_message(crate::OverlayHostMessage::guidance_command(
            GuidanceCommand::UpsertMark {
                mark: Box::new(GuidanceMarkSpec {
                    id: "pending-stall".to_string(),
                    scope: GuidanceScope {
                        session_id: "sess-stalled".to_string(),
                        generation: 1,
                        target: GuidanceTargetRef {
                            window_id: Some("4242".to_string()),
                            control_id: None,
                            target_revision: Some(1),
                            owner_pid: Some(777),
                        },
                        screen_id: None,
                    },
                    anchor: GuidanceAnchor::DesktopLogical,
                    geometry: GuidanceMarkGeometry::PendingDecision {
                        bounds: GuidanceRect {
                            x: 10.0,
                            y: 10.0,
                            width: 60.0,
                            height: 30.0,
                        },
                        decision_id: "dec-stall".to_string(),
                        action_hint: Some("Approve".to_string()),
                    },
                    tone: GuidanceTone::PendingDecision,
                    ttl_ms: Some(10_000),
                    reduced_motion: None,
                    require_capture_exclusion: false,
                    authority: GuidanceAuthority::PendingDecisionFeedbackOnly,
                }),
            },
        ));
        assert!(pending.ok);
        assert_eq!(
            pending.guidance_status.as_ref().unwrap().active_mark_count,
            11
        );
        assert_eq!(
            host.platform.stacking_target.borrow().as_deref(),
            Some("4242")
        );
        assert!(
            !host.glow_active(),
            "guide-only marks must never enable agent-in-control edge glow"
        );

        let stopped = host.handle_message(crate::OverlayHostMessage::guidance_command(
            GuidanceCommand::Invalidate {
                event: GuidanceInvalidationEvent::SessionStopped {
                    session_id: "sess-stalled".to_string(),
                },
            },
        ));
        assert!(stopped.ok);
        assert_eq!(
            stopped.guidance_status.as_ref().unwrap().active_mark_count,
            0
        );

        let clear = host.handle_message(crate::OverlayHostMessage::guidance_command(
            GuidanceCommand::ClearAll {
                reason: GuidanceClearReason::ExplicitClear,
            },
        ));
        assert!(clear.ok);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(50),
            "stalled renderer must never delay guidance or stop/clear requests: elapsed={elapsed:?}"
        );
        // Simulate presentation catching up on a clean frame -> idle tick cadence resumes.
        let clean = host.guidance.resolve_frame(
            &crate::guidance::PresentationEnv::default(),
            0,
            Instant::now(),
        );
        host.guidance.record_presented(&clean, Instant::now());
        host.last_guidance = clean;
        host.actions.needs_tick = false;
        assert_eq!(host.pointer_tick_interval(), crate::IDLE_TICK_INTERVAL);
    }

    #[test]
    fn static_guidance_marks_revalidate_on_idle_tick_and_skip_steady_draws() {
        use sky_cua_platform::model::{
            GuidanceAnchor, GuidanceAuthority, GuidanceCommand, GuidanceMarkGeometry,
            GuidanceMarkSpec, GuidanceRect, GuidanceScope, GuidanceTargetObservation,
            GuidanceTargetRef, GuidanceTone, Point2,
        };
        use std::time::Instant;

        let initial_bounds = GuidanceRect {
            x: 100.0,
            y: 120.0,
            width: 300.0,
            height: 200.0,
        };

        let make_host_with_static_mark = || {
            let mut host = test_host(None);
            host.platform.live_targets.borrow_mut().insert(
                "4242".to_string(),
                crate::guidance::TargetLiveState {
                    present_on_screen: true,
                    on_active_space: true,
                    owner_pid: Some(777),
                    bounds: Some(initial_bounds),
                    screen_id: Some("display-1".to_string()),
                    ambiguous: false,
                },
            );
            assert!(
                host.handle_message(crate::OverlayHostMessage::guidance_command(
                    GuidanceCommand::UpdateTarget {
                        observation: GuidanceTargetObservation {
                            window_id: "4242".to_string(),
                            control_id: None,
                            owner_pid: Some(777),
                            target_revision: Some(1),
                            screen_id: Some("display-1".to_string()),
                            bounds: Some(initial_bounds),
                            on_active_space: true,
                            ambiguous: false,
                            has_reliable_transform: true,
                        },
                    },
                ))
                .ok
            );
            assert!(
                host.handle_message(crate::OverlayHostMessage::guidance_command(
                    GuidanceCommand::UpsertMark {
                        mark: Box::new(GuidanceMarkSpec {
                            id: "static-mark".to_string(),
                            scope: GuidanceScope {
                                session_id: "sess-static".to_string(),
                                generation: 1,
                                target: GuidanceTargetRef {
                                    window_id: Some("4242".to_string()),
                                    control_id: None,
                                    target_revision: Some(1),
                                    owner_pid: Some(777),
                                },
                                screen_id: None,
                            },
                            anchor: GuidanceAnchor::DesktopLogical,
                            geometry: GuidanceMarkGeometry::Point {
                                position: Point2 { x: 150.0, y: 180.0 },
                                radius_px: Some(8.0),
                            },
                            tone: GuidanceTone::Guide,
                            ttl_ms: Some(15_000),
                            reduced_motion: Some(true),
                            require_capture_exclusion: true,
                            authority: GuidanceAuthority::GuideOnly,
                        }),
                    },
                ))
                .ok
            );
            // Simulate initial paint already completed so `should_animate()` is false.
            let env = host.presentation_env();
            let now = Instant::now();
            let frame = host
                .guidance
                .resolve_frame(&env, super::super::current_epoch_ms(), now);
            assert_eq!(frame.marks.len(), 1);
            assert!(!frame.animating);
            host.guidance.record_presented(&frame, now);
            host.last_guidance = frame;
            assert!(!host.should_animate());
            host.platform.render_attempts.set(0);
            host.platform.maintain_stacking_calls.set(0);
            host
        };

        // 1. Steady tick: maintains stacking, performs ZERO redraws.
        {
            let mut host = make_host_with_static_mark();
            host.tick();
            assert_eq!(host.platform.maintain_stacking_calls.get(), 1);
            assert_eq!(
                host.platform.render_attempts.get(),
                0,
                "steady static guidance mark must perform 0 idle GPU draws"
            );
            assert_eq!(host.guidance.status().active_mark_count, 1);
        }

        // 2. Target window closes -> static mark removed on idle tick and redraw/hide triggered.
        {
            let mut host = make_host_with_static_mark();
            host.platform
                .live_targets
                .borrow_mut()
                .get_mut("4242")
                .unwrap()
                .present_on_screen = false;
            host.tick();
            assert_eq!(host.guidance.status().active_mark_count, 0);
            assert_eq!(host.platform.stacking_target.borrow().as_deref(), None);
            assert_eq!(host.platform.render_attempts.get(), 1);
        }

        // 3. Target window moves without reliable transform -> static mark invalidated on idle tick.
        {
            let mut host = make_host_with_static_mark();
            host.platform
                .live_targets
                .borrow_mut()
                .get_mut("4242")
                .unwrap()
                .bounds = Some(GuidanceRect {
                x: 450.0,
                y: 300.0,
                width: 300.0,
                height: 200.0,
            });
            host.tick();
            assert_eq!(host.guidance.status().active_mark_count, 0);
            assert_eq!(host.platform.stacking_target.borrow().as_deref(), None);
            assert_eq!(host.platform.render_attempts.get(), 1);
        }

        // 4. Target window PID changes -> static mark invalidated on idle tick.
        {
            let mut host = make_host_with_static_mark();
            host.platform
                .live_targets
                .borrow_mut()
                .get_mut("4242")
                .unwrap()
                .owner_pid = Some(999);
            host.tick();
            assert_eq!(host.guidance.status().active_mark_count, 0);
            assert_eq!(host.platform.stacking_target.borrow().as_deref(), None);
            assert_eq!(host.platform.render_attempts.get(), 1);
        }

        // 5. Screen locks -> static mark cleared on idle tick, and never resurrects on unlock.
        {
            let mut host = make_host_with_static_mark();
            host.platform.screen_locked.set(true);
            host.tick();
            assert_eq!(host.guidance.status().active_mark_count, 0);
            assert_eq!(host.platform.stacking_target.borrow().as_deref(), None);
            assert_eq!(host.platform.render_attempts.get(), 1);

            host.platform.screen_locked.set(false);
            host.last_guidance = crate::guidance::ResolvedGuidanceFrame::default();
            host.tick();
            assert_eq!(host.guidance.status().active_mark_count, 0);
        }
    }
}
