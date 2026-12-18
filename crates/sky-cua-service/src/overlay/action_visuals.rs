//! Mac actions coalesce between explicit cursor commands. The worker drains
//! both in desktop-lane order. Only capture and teardown wait for a drain.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use sky_cua_platform::{
    effect_trace::{self, Event, Trace},
    model::CuaCancellation,
};
use tokio::sync::{Mutex, MutexGuard, oneshot, watch};

use super::*;

enum Publication {
    Target,
    Feedback,
    None,
}

struct Update {
    publication: Publication,
    inherit_point: bool,
    call: u64,
    state: Option<AgentCursorState>,
    gesture: Option<AgentOverlayGestureEvent>,
}

type Command = Box<dyn FnOnce(&mut OverlayController) + Send + Sync>;

enum Work {
    Action(Box<Update>),
    Command(Command),
}

pub(crate) struct ActionVisuals {
    pub(super) controller: Arc<Mutex<OverlayController>>,
    enabled: bool,
    guidance_enabled: bool,
    pending: watch::Sender<VecDeque<Work>>,
    command_lane: Arc<Mutex<()>>,
    calls: AtomicU64,
    dropped: Arc<AtomicU64>,
    trace: Trace,
}

impl From<OverlayController> for ActionVisuals {
    fn from(controller: OverlayController) -> Self {
        let enabled = controller.agent_cursor_mode != CursorMode::Never;
        Self {
            enabled,
            guidance_enabled: enabled && !controller.host.is_disabled(),
            controller: Arc::new(Mutex::new(controller)),
            pending: watch::channel(VecDeque::new()).0,
            command_lane: Arc::default(),
            calls: AtomicU64::new(0),
            dropped: Arc::default(),
            trace: effect_trace::process().clone(),
        }
    }
}

impl ActionVisuals {
    /// Whether this service can reach an overlay host for guidance at all.
    pub(crate) fn guidance_enabled(&self) -> bool {
        self.guidance_enabled
    }

    pub(crate) async fn lock(&self) -> MutexGuard<'_, OverlayController> {
        if !self.pending.borrow().is_empty() {
            let _ = self.pending.subscribe().wait_for(VecDeque::is_empty).await;
        }
        self.controller.lock().await
    }

    /// Reserve a single explicit operation *before* taking the input lane.
    /// The worker owns the permit even if the caller disconnects, bounding
    /// the queue to one command and a replaceable action on either side.
    pub(crate) async fn command(
        &self,
        desktop_lane: &Mutex<()>,
        operation: impl FnOnce(&mut OverlayController) -> AgentCursorStatus + Send + Sync + 'static,
    ) -> AgentCursorStatus {
        let permit = self.command_lane.clone().lock_owned().await;
        let (tx, rx) = oneshot::channel();
        {
            let _lane = desktop_lane.lock().await;
            self.enqueue(Work::Command(Box::new(move |controller| {
                let _ = tx.send(operation(controller));
                drop(permit);
            })));
        }
        let mut status = rx.await.expect("cursor worker dropped the operation");
        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped != 0 {
            status.diagnostics.push(diagnostic(
                "AgentCursorUpdatesDropped",
                "Superseded or undelivered cursor updates since service start.",
                Some(format!("count={dropped}")),
            ));
        }
        status
    }

    pub(crate) fn begin(&self, request: &ActionRequest) -> PendingVisual<'_> {
        let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        let mut visual = PendingVisual {
            owner: self,
            call,
            target: None,
        };
        if self.enabled {
            visual.target = mac_target(request);
            if let Some(state) = visual.target.clone() {
                self.trace.record(call, Event::CursorPublish);
                self.publish(Update {
                    publication: Publication::Target,
                    inherit_point: false,
                    call,
                    state: Some(state),
                    gesture: None,
                });
            }
        }
        self.trace.record(call, Event::Dispatch);
        visual
    }

    fn publish(&self, update: Update) {
        // Only the empty -> occupied transition schedules work. A worker
        // takes the slot *after* obtaining the controller, so even during
        // startup or stalled I/O there is at most one waiting worker.
        let call = update.call;
        // Publication and completion are serialized by the desktop lane.
        // A dropped guard must never withdraw a newer action.
        if self.calls.load(Ordering::Relaxed) != call {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.enqueue(Work::Action(Box::new(update)));
    }

    fn enqueue(&self, mut work: Work) {
        let mut start = false;
        self.pending.send_modify(|queue| {
            start = queue.is_empty();
            if let (Some(Work::Action(old)), Work::Action(new)) = (queue.back(), &mut work) {
                // A key can replace a pending click or its withdrawal. Resolve
                // its point against that update before discarding the slot.
                if !old.inherit_point {
                    new.inherit_from(old.state.as_ref());
                    new.inherit_point = false;
                }
                if old.call != new.call {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
                // Only an unsent target can be lost here. Once the worker
                // takes it, the host owns its presentation outcome.
                if matches!(old.publication, Publication::Target) {
                    if old.call == new.call && new.state.is_some() {
                        new.publication = Publication::Target;
                    } else {
                        self.trace.record(old.call, Event::Lost);
                    }
                }
                queue.pop_back();
            }
            queue.push_back(work);
        });
        if !start {
            return;
        }
        let controller = self.controller.clone();
        let pending = self.pending.clone();
        let dropped = self.dropped.clone();
        tokio::task::spawn_blocking(move || {
            let mut controller = controller.blocking_lock();
            loop {
                // Coalesce through startup. Do not hold the watch lock over I/O.
                let action = matches!(pending.borrow().front(), Some(Work::Action(_)));
                let ready = match &mut controller.host {
                    OverlayHostConnection::Transport(host) if action => {
                        host.ensure_running().is_ok()
                    }
                    _ => true,
                };
                let mut next = None;
                let mut last = false;
                pending.send_modify(|queue| {
                    next = queue.pop_front();
                    last = queue.is_empty();
                });
                match next.expect("a worker owns a nonempty queue") {
                    Work::Command(command) => command(&mut controller),
                    Work::Action(update) => {
                        // A missing reply cannot tell us whether the host
                        // submitted a frame. Leave that publication unresolved.
                        if !controller.apply_visual(*update, ready) {
                            dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                if last {
                    return;
                }
            }
        });
    }
}

pub(crate) struct PendingVisual<'a> {
    owner: &'a ActionVisuals,
    call: u64,
    target: Option<AgentCursorState>,
}

impl PendingVisual<'_> {
    pub(crate) fn finish(
        mut self,
        request: &ActionRequest,
        outcome: &mut ActionOutcome,
        peer: Option<&CuaCancellation>,
    ) {
        if !self.owner.enabled
            || !outcome.success
            || peer.is_some_and(CuaCancellation::is_cancelled)
        {
            return;
        }
        let call = self.call;
        let publication = if self.target.is_some() {
            Publication::Feedback
        } else {
            Publication::None
        };
        let mut state = outcome
            .agent_cursor
            .clone()
            .or(self.target.take())
            .unwrap_or_else(|| AgentCursorState {
                window_handle: cursor_geometry::cursor_window_handle(request),
                visible: true,
                sequence: 0,
                model_point: None,
                native_point: None,
                snapshot_id: request.snapshot_id.clone(),
                source_action: Some(request.action.clone()),
                updated_at_ms: now_ms(),
            });
        state.sequence = call;
        let gesture = state.native_point.as_ref().and_then(|point| {
            let mut gesture = gesture_from_action_request(request, call)?;
            if request.action == sky_cua_platform::model::ActionName::Drag {
                gesture.duration_ms =
                    sky_cua_platform::overlay_spec::shared::timing::SWIPE_VISUAL_MIN_MS;
            }
            let end = gesture.points.last_mut()?;
            end.x = point.x;
            end.y = point.y;
            gesture.coordinate_space = point.coordinate_space.clone();
            gesture.mapping_id.clone_from(&point.mapping_id);
            Some(gesture)
        });
        outcome.agent_cursor = Some(state.clone());
        self.owner.publish(Update {
            publication,
            inherit_point: state.native_point.is_none() && state.model_point.is_none(),
            call,
            state: Some(state),
            gesture,
        });
    }
}

impl Drop for PendingVisual<'_> {
    fn drop(&mut self) {
        // A refusal, cancellation or dropped request withdraws its point.
        if self.target.is_some() {
            self.owner.publish(Update {
                publication: Publication::None,
                inherit_point: false,
                call: self.call,
                state: None,
                gesture: None,
            });
        }
    }
}

#[cfg(target_os = "macos")]
fn mac_target(request: &ActionRequest) -> Option<AgentCursorState> {
    use sky_cua_macos::{MacosDesktopBackend, coords::CaptureGeometry};
    use sky_cua_platform::model::{AgentCursorPoint, CoordinateSpace};
    let (x, y) = MacosDesktopBackend::cursor_destination(request)?;
    let capture = request.resolved_capture.as_ref();
    let mapping_id = capture.and_then(|c| c.mapping_id.clone());
    let model_point = capture.and_then(|capture| {
        let geometry = CaptureGeometry::from_capture(capture).ok()??;
        let (x, y) = geometry.desktop_to_stream((x, y));
        Some(AgentCursorPoint {
            x,
            y,
            coordinate_space: CoordinateSpace::StreamPixels,
            mapping_id: mapping_id.clone(),
        })
    });
    Some(AgentCursorState {
        window_handle: cursor_geometry::cursor_window_handle(request),
        visible: true,
        sequence: 0,
        model_point,
        native_point: Some(AgentCursorPoint {
            x,
            y,
            coordinate_space: CoordinateSpace::DesktopLogical,
            mapping_id,
        }),
        snapshot_id: request.snapshot_id.clone(),
        source_action: Some(request.action.clone()),
        updated_at_ms: now_ms(),
    })
}

#[cfg(not(target_os = "macos"))]
fn mac_target(request: &ActionRequest) -> Option<AgentCursorState> {
    state_from_action_request(request)
}

impl Update {
    fn inherit_from(&mut self, previous: Option<&AgentCursorState>) {
        if self.inherit_point
            && let Some(state) = &mut self.state
            && let Some(previous) = previous
            && previous.window_handle == state.window_handle
        {
            state.native_point.clone_from(&previous.native_point);
            state.model_point.clone_from(&previous.model_point);
        }
    }
}

impl OverlayController {
    fn apply_visual(&mut self, mut update: Update, ready: bool) -> bool {
        if !ready {
            self.host_capabilities = None;
            self.host_lifecycle_state = AgentOverlayHostLifecycleState::ProcessUnavailable;
        }
        update.inherit_from(self.state.as_ref());
        let Some(state) = update.state else {
            // A withdrawn point must not reappear on Show or a later key.
            self.state = None;
            return ready
                && self
                    .send_host_message(OverlayHostMessageKind::SetCursor, None, None, None)
                    .host_delivered;
        };
        let state = self.normalize_state(state);
        let mut gesture = update.gesture;
        if let Some(event) = &mut gesture {
            event.sequence = state.sequence;
        }
        self.state = Some(state.clone());
        if !ready {
            return false;
        }
        let message = OverlayHostMessage {
            version: OVERLAY_HOST_PROTOCOL_VERSION,
            kind: OverlayHostMessageKind::SetCursor,
            state: Some(state),
            gesture,
            // A key can retain the old hotspot without publishing a target.
            sequence: Some(match update.publication {
                Publication::None => 0,
                _ => update.call,
            }),
            reason: None,
            arrival_wait: None,
            guidance: None,
        };
        match self.host.send(message) {
            Ok(reply) => {
                let delivered = reply.ok && reply.version == OVERLAY_HOST_PROTOCOL_VERSION;
                self.apply_host_reply(reply);
                delivered
            }
            Err(_) => {
                self.host_capabilities = None;
                self.host_lifecycle_state = AgentOverlayHostLifecycleState::ProcessUnavailable;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::action_request;
    use super::*;
    use sky_cua_platform::model::ActionName;

    fn latest(queue: &VecDeque<Work>) -> &Update {
        let Some(Work::Action(update)) = queue.back() else {
            panic!("no action")
        };
        update
    }

    fn click() -> ActionRequest {
        let mut request = action_request(ActionName::Click, serde_json::json!({"x":12,"y":14}));
        request
            .resolved_capture
            .as_mut()
            .unwrap()
            .logical_to_pixel_scale = Some(1.0);
        request
    }

    fn success() -> ActionOutcome {
        ActionOutcome {
            success: true,
            code: "Ok".into(),
            message: String::new(),
            diagnostics: Vec::new(),
            agent_cursor: None,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unavailable_host_preserves_synthetic_point_and_withdraws_refused_target() {
        let missing = sky_cua_platform::test_support::unique_temp_dir("missing-action-host");
        let visuals = ActionVisuals::from(OverlayController::new_for_tests_with_host(
            missing.join("absent"),
            missing.join("absent.sock"),
        ));
        let request = click();
        visuals
            .begin(&request)
            .finish(&request, &mut success(), None);
        let state = visuals
            .lock()
            .await
            .state()
            .expect("retain synthetic cursor without host");
        assert!(state.visible && state.model_point.is_some());
        drop(visuals.begin(&request));
        assert!(visuals.lock().await.state().is_none());
        std::fs::remove_dir_all(missing).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn host_cannot_echo_a_withdrawn_point_on_status_show_or_key() {
        let dir = sky_cua_platform::test_support::unique_temp_dir("withdraw");
        let binary = dir.join("overlay");
        test_support::write_fake_overlay_host(&binary);
        let visuals = ActionVisuals::from(OverlayController::new_for_tests_with_host(
            binary,
            dir.join("cursor.sock"),
        ));
        let key = action_request(ActionName::PressKey, serde_json::json!({"key":"a"}));
        for coalesce in [false, true] {
            let guard = visuals.begin(&click());
            let mut controller = visuals.lock().await;
            let status = controller.status();
            assert!(status.host_delivered && status.state.unwrap().native_point.is_some());
            drop(guard);
            if !coalesce {
                drop(controller);
                controller = visuals.lock().await;
                assert!(controller.status().state.is_none());
                assert!(controller.show().state.is_none());
            }
            visuals.begin(&key).finish(&key, &mut success(), None);
            drop(controller);
            assert!(
                visuals
                    .lock()
                    .await
                    .status()
                    .state
                    .unwrap()
                    .native_point
                    .is_none()
            );
        }
        drop(visuals);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn keyboard_restores_idle_point_but_never_a_withdrawn_one() {
        let visuals = ActionVisuals::from(OverlayController::new_for_tests());
        let request = click();
        visuals
            .begin(&request)
            .finish(&request, &mut success(), None);
        {
            let mut controller = visuals.lock().await;
            controller.state.as_mut().unwrap().updated_at_ms = 0;
            controller.hide_idle_overlay();
            assert!(!controller.state().unwrap().visible);
        }
        let key = action_request(ActionName::PressKey, serde_json::json!({"key":"a"}));
        for expected in [true, false] {
            visuals.begin(&key).finish(&key, &mut success(), None);
            let restored = visuals.lock().await.state().unwrap();
            assert!(restored.visible);
            assert_eq!(restored.native_point.is_some(), expected);
            drop(visuals.begin(&request));
            drop(visuals.lock().await);
        }
    }

    #[tokio::test]
    async fn only_newest_committed_click_can_publish_feedback() {
        let visuals = ActionVisuals::from(OverlayController::new_for_tests());
        let lock = visuals.lock().await;
        let request = click();
        let stale = visuals.begin(&request);
        let cancelled = visuals.begin(&request);
        let current = visuals.begin(&request);
        assert!(latest(&visuals.pending.borrow()).gesture.is_none());

        let mut result = success();
        let mut backend = current.target.clone().unwrap();
        backend.native_point.as_mut().unwrap().x = 73.0;
        result.agent_cursor = Some(backend);
        current.finish(&request, &mut result, None);
        drop(cancelled);
        stale.finish(&request, &mut success(), None);
        {
            let slot = visuals.pending.borrow();
            let latest = latest(&slot);
            assert_eq!(latest.call, 3);
            assert_eq!(latest.gesture.as_ref().unwrap().points[0].x, 73.0);
        }
        drop(lock);
        assert_eq!(
            visuals
                .lock()
                .await
                .state()
                .unwrap()
                .native_point
                .unwrap()
                .x,
            73.0
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn coalescing_feedback_does_not_report_a_second_target_outcome() {
        let dir = sky_cua_platform::test_support::unique_temp_dir("cursor-trace");
        let trace = dir.join("events");
        let binary = dir.join("overlay");
        test_support::write_fake_overlay_host(&binary);
        let mut visuals = ActionVisuals::from(OverlayController::new_for_tests_with_host(
            binary,
            dir.join("cursor.sock"),
        ));
        visuals.trace =
            Trace::from_env(&sky_cua_platform::Env::empty().with("SKY_CUA_EFFECT_TRACE", &trace));
        let request = click();
        let sent = visuals.begin(&request);
        let mut controller = visuals.lock().await;
        assert!(controller.status().host_delivered);
        // The host owns the first target. Hold delivery of its feedback,
        // a second complete click, then a withdrawn third target.
        sent.finish(&request, &mut success(), None);
        visuals
            .begin(&request)
            .finish(&request, &mut success(), None);
        drop(visuals.begin(&request));
        let last = visuals.begin(&request);
        let events = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let events: Vec<serde_json::Value> = std::fs::read_to_string(&trace)
                    .unwrap_or_default()
                    .lines()
                    .map_while(|line| serde_json::from_str(line).ok())
                    .collect();
                if events
                    .iter()
                    .any(|e| e["call"] == 4 && e["event"] == "dispatch")
                {
                    break events;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        drop(last);
        drop(controller);
        drop(visuals.lock().await);
        drop(visuals);
        std::fs::remove_dir_all(dir).unwrap();
        let lost: Vec<_> = events
            .iter()
            .filter(|e| e["event"] == "lost")
            .map(|e| e["call"].as_u64().unwrap())
            .collect();
        assert_eq!(lost, [2, 3]);
    }

    #[tokio::test]
    async fn refusal_and_peer_cancellation_withdraw_preposition_without_a_pulse() {
        let visuals = ActionVisuals::from(OverlayController::new_for_tests());
        let lock = visuals.lock().await;
        let request = click();
        let peer = CuaCancellation::new();
        for refused in [true, false] {
            let guard = visuals.begin(&request);
            let mut outcome = success();
            outcome.success = !refused;
            if !refused {
                peer.cancel();
            }
            guard.finish(&request, &mut outcome, Some(&peer));
            let slot = visuals.pending.borrow();
            let update = latest(&slot);
            assert!(update.state.is_none() && update.gesture.is_none());
        }
        drop(lock);
        assert!(visuals.lock().await.state().is_none());
    }

    #[tokio::test]
    async fn disabled_cursor_never_enqueues_or_starts_the_host() {
        let mut controller = OverlayController::new_for_tests();
        controller.agent_cursor_mode = CursorMode::Never;
        let visuals = ActionVisuals::from(controller);
        let _lock = visuals.lock().await;
        let request = click();
        let mut outcome = success();
        visuals.begin(&request).finish(&request, &mut outcome, None);
        assert!(outcome.agent_cursor.is_none());
        assert!(visuals.pending.borrow().is_empty());
    }
}
