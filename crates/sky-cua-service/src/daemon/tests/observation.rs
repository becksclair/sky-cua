//! Faults during one AppShot read, on a paused clock.
//!
//! The backend holds one window whose pixels and semantics are independent
//! counters. A fault changes it at a chosen point of the read, as an
//! application could.
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use sky_cua_platform::backend::ActionTargeting;
use sky_cua_platform::model::{
    AppShotRejectionReason, MacWindowTarget, ObservationAuthority, ObservationCause as Cause,
    ObservationClose, ObservationConfidence as Confidence, ObservationDisplay,
    ObservationEvidence as Evidence, ObservationMark, ObservationReuse as Reuse, ObservationStatus,
    ObservationSurface,
};
use sky_cua_platform::{appshot_artifacts_dir_with_env, capture_artifacts_dir_with_env};

use super::*;

/// As many native reads as the Mac backend retains.
const RETAINED: usize = 16;

type Change = fn(&mut World);

#[derive(Clone, Debug)]
enum Fault {
    /// After the first sample and before the screenshot.
    Before(Change),
    /// Between the screenshot and the Accessibility read.
    Between(Change),
    /// Before the screenshot and again after it.
    Around(Change, Change),
    /// The capture itself fails.
    Capture(Change),
}

#[derive(Debug)]
struct World {
    marks: [ObservationMark; 2],
    gone: bool,
    visual: u64,
    semantic: u64,
    /// Accessibility notifications. A silent change adds none.
    signals: u64,
    preview: bool,
    effect_pending: bool,
    read_time: Duration,
    faults: VecDeque<Fault>,
    reads: usize,
    retained: VecDeque<String>,
    /// Raises that no read has reported, and those each read reported.
    raised: Vec<DiagnosticEntry>,
    reported: std::collections::HashMap<String, Vec<DiagnosticEntry>>,
    /// Happens before the next separate sample, such as the last check.
    on_sample: Option<Change>,
    writes: usize,
    /// A decodable screenshot, so that the service can draw its cursor on it.
    picture: Option<Vec<u8>>,
    shots: std::collections::HashMap<String, (u64, u64, u64)>,
}

impl World {
    fn paint(&mut self) {
        self.visual += 1;
        if let Some((_, repaints)) = &mut self.marks[0].repaint {
            *repaints += 1;
        }
    }
}

#[derive(Clone, Debug)]
struct Faulty {
    world: Arc<Mutex<World>>,
    dir: PathBuf,
    env: Env,
}

fn rect(x: f64) -> RectF {
    RectF {
        x,
        y: 20.0,
        width: 480.0,
        height: 320.0,
        space: CoordinateSpace::DesktopLogical,
    }
}

fn mark(pid: u32, window_id: u32) -> ObservationMark {
    ObservationMark {
        service: 1,
        authority: ObservationAuthority {
            epoch: 0,
            accessibility: true,
        },
        pid,
        started_at: 7,
        window_id,
        frame: rect(10.0),
        focused: true,
        surfaces: vec![ObservationSurface {
            window_id,
            frame: rect(10.0),
        }],
        displays: vec![ObservationDisplay {
            display_id: "1".into(),
            frame: None,
            scale: Some(2.0),
        }],
        repaint: Some((1, 1)),
    }
}

impl Faulty {
    fn new() -> Self {
        let dir = unique_temp_dir("observation");
        let env = Env::process().with("XDG_RUNTIME_DIR", &dir);
        std::fs::create_dir_all(capture_artifacts_dir_with_env(&env)).unwrap();
        Self {
            env,
            world: Arc::new(Mutex::new(World {
                marks: [mark(42, 34), mark(43, 35)],
                gone: false,
                visual: 1,
                semantic: 1,
                signals: 0,
                preview: true,
                effect_pending: false,
                read_time: Duration::from_millis(80),
                faults: VecDeque::new(),
                reads: 0,
                retained: VecDeque::new(),
                raised: vec![],
                reported: Default::default(),
                on_sample: None,
                writes: 0,
                picture: None,
                shots: Default::default(),
            })),
            dir,
        }
    }

    fn daemon(&self) -> ServiceDaemon {
        daemon_with_backend(Box::new(self.clone())).with_env(self.env.clone())
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    fn fault(&self, fault: Fault) {
        self.world().faults.push_back(fault);
    }

    fn current(&self, window_id: u32) -> Option<ObservationMark> {
        let world = self.world();
        let mark = world.marks.iter().find(|m| m.window_id == window_id)?;
        let mut mark = mark.clone();
        if !world.preview {
            mark.repaint = None;
        }
        (!world.gone).then_some(mark)
    }

    fn artifacts(&self) -> usize {
        let count = |dir: PathBuf| std::fs::read_dir(dir).map_or(0, |entries| entries.count());
        count(capture_artifacts_dir_with_env(&self.env))
            + count(appshot_artifacts_dir_with_env(&self.env))
    }
}

#[async_trait::async_trait]
impl DesktopBackend for Faulty {
    fn supports_mac_cua(&self) -> bool {
        true
    }

    fn action_targeting(&self) -> ActionTargeting {
        ActionTargeting::RequestWindow
    }

    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        Ok(environment())
    }

    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        Ok(vec![])
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>, BackendError> {
        Ok(vec![
            self.resolve_window_target(&WindowTarget::default()).await?,
        ])
    }

    async fn focused_window(&self) -> Result<Option<WindowInfo>, BackendError> {
        self.resolve_window_target(&WindowTarget::default())
            .await
            .map(Some)
    }

    async fn resolve_window_target(
        &self,
        target: &WindowTarget,
    ) -> Result<WindowInfo, BackendError> {
        let id = target.window_id.as_deref().unwrap_or("34").parse().unwrap();
        let mark = self.current(id).ok_or_else(|| {
            BackendError::new(BackendErrorCode::InvalidRequest, "the window is gone")
        })?;
        Ok(WindowInfo {
            window_id: id.to_string(),
            pid: Some(mark.pid),
            bounds: Some(mark.frame),
            focused: mark.focused,
            ..fake_window()
        })
    }

    async fn get_app_state(
        &self,
        _: Option<AppSelector>,
        _: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        Ok(snapshot(None, vec![]))
    }

    async fn get_app_state_for_window(
        &self,
        window: &WindowInfo,
        _: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        let fault = {
            let mut world = self.world();
            world.reads += 1;
            world.faults.pop_front()
        };
        let apply = |change: Change| change(&mut self.world());
        match fault {
            Some(Fault::Before(change) | Fault::Around(change, _)) => apply(change),
            Some(Fault::Capture(change)) => {
                apply(change);
                return Err(BackendError::new(
                    BackendErrorCode::CaptureSourceGeometryMissing,
                    "the capture failed",
                ));
            }
            _ => {}
        }
        let visual = self.world().visual;
        let half = self.world().read_time / 2;
        tokio::time::sleep(half).await;
        if let Some(Fault::Between(change) | Fault::Around(_, change)) = fault {
            apply(change);
        }
        let semantic = self.world().semantic;
        tokio::time::sleep(half).await;

        let id = sky_cua_platform::snapshot::new_snapshot_id();
        let path = capture_artifacts_dir_with_env(&self.env).join(format!("{id}.jpg"));
        let picture = self.world().picture.clone();
        std::fs::write(
            &path,
            picture.unwrap_or_else(|| visual.to_string().into_bytes()),
        )
        .unwrap();
        let mut capture = capture_with_path(&path);
        capture.capture_scope = CaptureScope::Window;
        let element = ElementNode {
            element_index: 0,
            parent_index: None,
            role: "window".into(),
            name: Some(format!("state {semantic}")),
            description: None,
            value: None,
            text: None,
            numeric_value: None,
            supports_editable_text: false,
            state_flags: vec![],
            semantic_actions: vec![],
            bounds: None,
            backend_ref: None,
        };
        let mut state = snapshot(Some(capture), vec![element]);
        state.snapshot_id = id.clone();
        state.environment.semantic_backend = SemanticBackendKind::MacosAccessibility;
        state.focused_app = Some(FocusedApp {
            window_handle: Some(window.window_id.clone()),
            pid: window.pid,
            ..fake_focused_app()
        });
        let mut world = self.world();
        let raised = std::mem::take(&mut world.raised);
        state.diagnostics.extend(raised.clone());
        world.reported.insert(id.clone(), raised);
        let signals = world.signals;
        world.shots.insert(id.clone(), (visual, semantic, signals));
        world.retained.push_back(id);
        if world.retained.len() > RETAINED {
            world.retained.pop_front();
        }
        Ok(state)
    }

    async fn open_observation(
        &self,
        window: &WindowInfo,
    ) -> Result<Option<ObservationMark>, BackendError> {
        Ok(self.current(window.window_id.parse().unwrap()))
    }

    async fn close_observation(
        &self,
        shot: &AppStateSnapshot,
        opened: &ObservationMark,
    ) -> ObservationClose {
        let now = self.current(opened.window_id);
        let world = self.world();
        let (visual, semantic, _) = world.shots[&shot.snapshot_id];
        let pixels = match (opened.repaint, now.as_ref().and_then(|now| now.repaint)) {
            (None, _) => Evidence::Missing,
            (Some(before), Some(after)) if before.0 == after.0 && before != after => {
                Evidence::Changed
            }
            (before, after) if before == after && visual == world.visual => Evidence::Unchanged,
            _ => Evidence::Unconfirmed,
        };
        ObservationClose {
            attachments: match &now {
                Some(now) if now.surfaces == opened.surfaces => Evidence::Unchanged,
                _ => Evidence::Changed,
            },
            pixels,
            semantics: if pixels != Evidence::Unchanged {
                Evidence::Missing
            } else if semantic != world.semantic || world.signals != 0 {
                Evidence::Changed
            } else {
                Evidence::Unchanged
            },
            effect_pending: world.effect_pending,
            now,
        }
    }

    async fn sample_observation(&self, mark: &ObservationMark) -> Option<ObservationMark> {
        let change = self.world().on_sample.take();
        if let Some(change) = change {
            change(&mut self.world());
        }
        self.current(mark.window_id)
    }

    fn discard_observation(&self, snapshot_id: &str) {
        let mut world = self.world();
        world.retained.retain(|id| id != snapshot_id);
        let raised = world.reported.remove(snapshot_id).unwrap_or_default();
        world.raised.splice(0..0, raised);
    }

    async fn execute_action(&self, _: ActionRequest) -> Result<ActionOutcome, BackendError> {
        self.world().writes += 1;
        Ok(success_outcome())
    }

    async fn execute_cua_action(
        &self,
        _: CuaBackendRequest,
        _: CuaCancellation,
    ) -> Result<CuaBackendResponse, BackendError> {
        self.world().writes += 1;
        Ok(CuaBackendResponse::Window(Box::new(success_outcome())))
    }
}

fn capture(target: Option<(u32, &str)>) -> ServiceRequest {
    ServiceRequest::MacAppShot {
        request_id: "read".into(),
        context: CuaRequestContext {
            session_id: "ours".into(),
            turn_id: "read".into(),
            deadline_ms: None,
            appshot_id: None,
        },
        frontmost: target.is_none(),
        target: target.map(|(pid, id)| MacWindowTarget {
            window_id: id.into(),
            pid,
        }),
        flags: AppShotCaptureFlags {
            include_ax_text: true,
        },
        background_only: false,
    }
}

const EXACT: Option<(u32, &str)> = Some((42, "34"));

async fn observe(daemon: &ServiceDaemon, target: Option<(u32, &str)>) -> AppShotEnvelope {
    let reply = daemon.handle(capture(target)).await;
    let ServiceResponse::AppShotCapture { result } = reply else {
        panic!("{reply:?}")
    };
    *result.appshot.unwrap()
}

fn status(shot: &AppShotEnvelope) -> &ObservationStatus {
    shot.observation.as_ref().unwrap()
}

fn click(shot: &AppShotEnvelope) -> ServiceRequest {
    serde_json::from_value(json!({
        "type": "mac_action", "window": {"window_id": "34", "pid": 42},
        "context": {"session_id": "ours", "turn_id": "act", "appshot_id": shot.appshot_id},
        "snapshot_id": shot.action_snapshot.snapshot_id,
        "operation": {"kind": "click", "x": 5, "y": 1},
    }))
    .unwrap()
}

fn mcp_click(shot: &AppShotEnvelope) -> ServiceRequest {
    ServiceRequest::ExecuteAction {
        request: Box::new(ActionRequest {
            action: ActionName::Click,
            appshot_id: Some(shot.appshot_id.clone()),
            snapshot_id: Some(shot.action_snapshot.snapshot_id.clone()),
            element_index: None,
            arguments: json!({"x": 5, "y": 1}),
            resolved_element: None,
            resolved_target_element: None,
            resolved_capture: None,
            resolved_focused_app: None,
            environment: None,
        }),
    }
}

fn refusal(reply: &ServiceResponse) -> &str {
    let ServiceResponse::Error { code, .. } = reply else {
        panic!("{reply:?}")
    };
    code
}

/// Each ends the first read's claim on the window.
fn identity_changes() -> Vec<(Cause, Change)> {
    vec![
        (Cause::ServiceChanged, |w| w.marks[0].service += 1),
        (Cause::AuthorityChanged, |w| w.marks[0].authority.epoch += 1),
        (Cause::OwnerChanged, |w| w.marks[0].started_at += 1),
        (Cause::WindowChanged, |w| w.marks[0].frame.x += 1.0),
        (Cause::DisplaysChanged, |w| {
            let scale = &mut w.marks[0].displays[0].scale;
            *scale = scale.map(|scale| scale + 1.0);
        }),
        (Cause::AttachmentsChanged, |w| {
            // A replacement sheet with the same frame.
            w.marks[0].surfaces.push(ObservationSurface {
                window_id: 90,
                frame: rect(30.0),
            });
        }),
    ]
}

#[tokio::test(start_paused = true)]
async fn a_drawn_cursor_keeps_the_digest_of_the_window_beneath_it() {
    let backend = Faulty::new();
    let mut picture = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(64, 64, image::Rgb([240, 240, 240]))
        .write_to(&mut picture, image::ImageFormat::Jpeg)
        .unwrap();
    backend.world().picture = Some(picture.into_inner());
    let daemon = backend.daemon();
    let plain = observe(&daemon, EXACT).await;
    assert_eq!(status(&plain).undrawn_frame_sha256, None);

    let mut drawn = vec![];
    for x in [8.0, 40.0] {
        daemon.overlay.lock().await.set_state(AgentCursorState {
            window_handle: None,
            visible: true,
            sequence: 0,
            model_point: Some(AgentCursorPoint {
                x,
                y: 8.0,
                coordinate_space: CoordinateSpace::StreamPixels,
                mapping_id: None,
            }),
            native_point: None,
            snapshot_id: None,
            source_action: Some(ActionName::Click),
            updated_at_ms: 0,
        });
        let shot = observe(&daemon, EXACT).await;
        assert_eq!(status(&shot).causes, [Cause::FrameUnconfirmed]);
        assert_eq!(
            status(&shot).undrawn_frame_sha256.as_ref(),
            Some(&plain.image.sha256)
        );
        drawn.push(shot.image.sha256);
    }
    assert_ne!(drawn[0], drawn[1]);
    assert_ne!(drawn[0], plain.image.sha256);
}

#[tokio::test(start_paused = true)]
async fn a_steady_window_is_verified_and_says_so_once() {
    let backend = Faulty::new();
    let daemon = backend.daemon();
    let shot = observe(&daemon, EXACT).await;
    assert_eq!(
        status(&shot),
        &ObservationStatus {
            confidence: Confidence::Verified,
            reuse: Reuse::Revalidate,
            causes: vec![],
            rejected: vec![],
            undrawn_frame_sha256: None,
        }
    );
    assert_eq!(shot.consistency, AppShotConsistency::Stable);
    let fenced = |shot: &AppShotEnvelope| {
        !shot
            .diagnostics
            .iter()
            .any(|entry| entry.code == "DesktopCaptureFenceUnavailable")
    };
    assert!(fenced(&shot));
    assert_eq!(backend.world().reads, 1);

    // Without a preview the same window claims nothing more than before.
    backend.world().preview = false;
    let shot = observe(&daemon, EXACT).await;
    assert_eq!(status(&shot).confidence, Confidence::Unverified);
    assert_eq!(
        status(&shot).causes,
        [Cause::FrameFenceUnavailable, Cause::SemanticsUnconfirmed]
    );
    assert_eq!(shot.consistency, AppShotConsistency::Partial);
    assert!(!fenced(&shot));
    assert_eq!(backend.world().reads, 2);
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_identity_change_discards_the_read_and_repeats_only_the_read() {
    for (cause, change) in identity_changes() {
        for fault in [Fault::Before(change), Fault::Between(change)] {
            let backend = Faulty::new();
            let daemon = backend.daemon();
            backend.fault(fault);
            let shot = observe(&daemon, EXACT).await;
            assert_eq!(status(&shot).rejected, [cause]);
            assert_eq!(status(&shot).confidence, Confidence::Verified, "{cause:?}");
            let world = backend.world();
            assert_eq!((world.reads, world.writes), (2, 0), "{cause:?}");
            assert_eq!(
                world.retained,
                std::slice::from_ref(&shot.action_snapshot.snapshot_id)
            );
            drop(world);
            assert_eq!(backend.artifacts(), 1, "{cause:?}");
            std::fs::remove_dir_all(backend.dir).unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn repeated_failures_leave_no_trace_and_cannot_evict_a_drag_pair() {
    let backend = Faulty::new();
    let daemon = backend.daemon();
    let caller = Some((15, 1));
    crate::snapshot_manager::DRAG_CALLER
        .scope(caller, async {
            // Fill every cache first.
            for _ in 0..RETAINED {
                observe(&daemon, EXACT).await;
            }
            let source = observe(&daemon, EXACT).await;
            let destination = observe(&daemon, Some((43, "35"))).await;
            let artifacts = backend.artifacts();
            let before = backend.world().reads;

            for (_, change) in identity_changes() {
                // Put back what the drag depends on. The read still saw it move.
                let marks = backend.world().marks.clone();
                for _ in 0..3 {
                    backend.fault(Fault::Between(change));
                }
                let reply = daemon.handle(capture(EXACT)).await;
                assert_eq!(refusal(&reply), "SnapshotStale");
                backend.world().marks = marks;
            }
            assert_eq!(backend.world().reads, before + 18);
            assert_eq!(backend.artifacts(), artifacts);
            for shot in [&source, &destination] {
                let id = &shot.action_snapshot.snapshot_id;
                assert!(backend.world().retained.contains(id));
            }

            let drag: ServiceRequest = serde_json::from_value(json!({
                "type": "mac_action", "window": {"window_id": "34", "pid": 42},
                "context": {
                    "session_id": "ours", "turn_id": "drag", "appshot_id": source.appshot_id
                },
                "snapshot_id": source.action_snapshot.snapshot_id,
                "operation": {
                    "kind": "drag_between", "from_x": 1, "from_y": 1, "to_x": 2, "to_y": 2,
                    "destination": {
                        "pid": 43, "window_id": "35",
                        "appshot_id": destination.appshot_id,
                        "snapshot_id": destination.action_snapshot.snapshot_id,
                    },
                },
            }))
            .unwrap();
            let reply = daemon.handle(drag.clone()).await;
            assert!(
                matches!(reply, ServiceResponse::MacAction { .. }),
                "{reply:?}"
            );
            assert_eq!(refusal(&daemon.handle(drag).await), "SnapshotStale");
            assert_eq!(backend.world().writes, 1);
        })
        .await;
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn either_drag_endpoint_losing_authority_refuses_the_drag() {
    for lost in [0, 1] {
        let backend = Faulty::new();
        let daemon = backend.daemon();
        crate::snapshot_manager::DRAG_CALLER
            .scope(Some((15, 1)), async {
                let source = observe(&daemon, EXACT).await;
                let destination = observe(&daemon, Some((43, "35"))).await;
                backend.world().marks[lost].started_at += 1;
                let drag = serde_json::from_value(json!({
                    "type": "mac_action", "window": {"window_id": "34", "pid": 42},
                    "context": {
                        "session_id": "ours", "turn_id": "drag", "appshot_id": source.appshot_id
                    },
                    "snapshot_id": source.action_snapshot.snapshot_id,
                    "operation": {
                        "kind": "drag_between", "from_x": 1, "from_y": 1, "to_x": 2, "to_y": 2,
                        "destination": {
                            "pid": 43, "window_id": "35",
                            "appshot_id": destination.appshot_id,
                            "snapshot_id": destination.action_snapshot.snapshot_id,
                        },
                    },
                }))
                .unwrap();
                assert_eq!(refusal(&daemon.handle(drag).await), "SnapshotStale");
                assert_eq!(backend.world().writes, 0);
            })
            .await;
        std::fs::remove_dir_all(backend.dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn independent_channel_changes_never_publish_a_verified_pair() {
    let paint: Change = World::paint;
    let twice: Change = |w| {
        w.paint();
        w.paint();
    };
    let speak: Change = |w| w.semantic += 1;
    let and_back: Change = |w| w.signals += 2;
    // The stream and the observer coalesce B away. Both endpoints show A.
    let silent_b: Change = |w| w.visual += 1;
    let silent_a: Change = |w| w.visual -= 1;
    let cases = [
        (Fault::Before(paint), Cause::FrameChanged, 2),
        (Fault::Between(paint), Cause::FrameChanged, 2),
        (Fault::Between(twice), Cause::FrameChanged, 2),
        (Fault::Between(and_back), Cause::SemanticsChanged, 2),
        (
            Fault::Around(silent_b, silent_a),
            Cause::FrameUnconfirmed,
            1,
        ),
    ];
    for (fault, cause, reads) in cases {
        let backend = Faulty::new();
        let daemon = backend.daemon();
        for _ in 0..2 {
            backend.fault(fault.clone());
        }
        let shot = observe(&daemon, EXACT).await;
        assert_eq!(
            status(&shot).confidence,
            Confidence::Unverified,
            "{fault:?}"
        );
        assert!(status(&shot).causes.contains(&cause), "{fault:?} {shot:?}");
        assert_eq!(status(&shot).rejected.len(), reads - 1, "{fault:?}");
        assert_eq!(backend.world().reads, reads, "{fault:?}");
        assert_eq!(
            shot.consistency,
            if reads == 2 {
                AppShotConsistency::ChangedDuringCapture
            } else {
                AppShotConsistency::Partial
            }
        );
        std::fs::remove_dir_all(backend.dir).unwrap();
    }

    // Semantics that settle on a new state are verified only after a repeat.
    let backend = Faulty::new();
    let daemon = backend.daemon();
    backend.fault(Fault::Around(speak, speak));
    let shot = observe(&daemon, EXACT).await;
    let AppShotCapture::Desktop {
        semantic_projection,
        ..
    } = &shot.capture
    else {
        panic!()
    };
    assert_eq!(semantic_projection["elements"][0]["name"], "state 3");
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_delayed_effect_is_never_hidden_by_agreeing_old_channels() {
    let backend = Faulty::new();
    let daemon = backend.daemon();
    backend.world().effect_pending = true;
    let shot = observe(&daemon, EXACT).await;
    assert_eq!(status(&shot).confidence, Confidence::Unverified);
    assert_eq!(status(&shot).causes, [Cause::EffectUnconfirmed]);
    assert_ne!(shot.consistency, AppShotConsistency::Stable);
    assert_eq!(backend.world().reads, 1);
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_focus_switch_rejects_frontmost_but_only_notes_an_exact_target() {
    let switch: Change = |w| w.marks[0].focused = false;
    let backend = Faulty::new();
    let daemon = backend.daemon();
    backend.fault(Fault::Between(switch));
    let shot = observe(&daemon, None).await;
    assert_eq!(status(&shot).rejected, [Cause::FocusChanged]);

    backend.world().marks[0].focused = true;
    backend.fault(Fault::Between(switch));
    let shot = observe(&daemon, EXACT).await;
    assert_eq!(status(&shot).causes, [Cause::FocusChanged]);
    assert!(status(&shot).rejected.is_empty());
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn repeats_stop_before_the_request_deadline() {
    let mut backend = Faulty::new();
    backend.env = backend.env.with(DEADLINE_ENV, "1000");
    backend.world().read_time = Duration::from_millis(400);
    let daemon = backend.daemon();
    for _ in 0..3 {
        backend.fault(Fault::Between(|w| w.marks[0].started_at += 1));
    }
    let start = tokio::time::Instant::now();
    let reply = daemon.handle(capture(EXACT)).await;
    assert_eq!(refusal(&reply), "SnapshotStale");
    assert_eq!(backend.world().reads, 2);
    assert_eq!(start.elapsed(), Duration::from_millis(800));

    // A read that cannot finish is dropped with what it retained.
    backend.world().read_time = Duration::from_millis(2000);
    let reply = daemon.handle(capture(EXACT)).await;
    assert_eq!(refusal(&reply), "DesktopRequestDeadlineExceeded");
    assert!(backend.world().retained.is_empty());
    assert_eq!(backend.artifacts(), 0);
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_failed_capture_repeats_only_when_the_window_changed() {
    let backend = Faulty::new();
    let daemon = backend.daemon();
    let valid = observe(&daemon, EXACT).await;
    let (_, sheet) = identity_changes().pop().unwrap();

    backend.fault(Fault::Capture(|_| {}));
    let reply = daemon.handle(capture(EXACT)).await;
    assert_eq!(refusal(&reply), "CaptureSourceGeometryMissing");
    assert_eq!(backend.world().reads, 2);
    assert_eq!(backend.artifacts(), 1);
    assert!(matches!(
        daemon.handle(click(&valid)).await,
        ServiceResponse::MacAction { .. }
    ));

    backend.fault(Fault::Capture(sheet));
    let shot = observe(&daemon, EXACT).await;
    assert_eq!(status(&shot).rejected, [Cause::AttachmentsChanged]);
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn both_callers_refuse_an_observation_whose_authority_is_lost() {
    let gone: Change = |w| w.gone = true;
    let lost = identity_changes()
        .into_iter()
        .filter(|(cause, _)| !matches!(cause, Cause::WindowChanged | Cause::AttachmentsChanged))
        .chain([(Cause::WindowChanged, gone)]);
    for (cause, change) in lost {
        let backend = Faulty::new();
        let daemon = backend.daemon();
        let shot = observe(&daemon, EXACT).await;
        change(&mut backend.world());
        assert_eq!(refusal(&daemon.handle(click(&shot)).await), "SnapshotStale");
        let reply = daemon.handle(mcp_click(&shot)).await;
        if backend.world().gone {
            assert_eq!(refusal(&reply), "AppShotRequired");
        } else {
            let ServiceResponse::AppShotRequired { rejection } = &reply else {
                panic!("{cause:?} {reply:?}")
            };
            assert_eq!(rejection.reason, AppShotRejectionReason::Stale);
        }
        assert_eq!(backend.world().writes, 0, "{cause:?}");
        std::fs::remove_dir_all(backend.dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn both_callers_refuse_an_observation_without_accessibility() {
    let backend = Faulty::new();
    backend.world().marks[0].authority.accessibility = false;
    let daemon = backend.daemon();
    let shot = observe(&daemon, EXACT).await;
    assert_eq!(status(&shot).reuse, Reuse::ReadOnly);
    for request in [click(&shot), mcp_click(&shot)] {
        assert_eq!(refusal(&daemon.handle(request).await), "PermissionRequired");
    }
    assert_eq!(backend.world().writes, 0);
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_missing_mark_is_refused_but_an_unscoped_snapshot_never_had_one() {
    let backend = Faulty::new();
    let daemon = backend.daemon();
    let shot = observe(&daemon, EXACT).await;
    let id = shot.action_snapshot.snapshot_id.clone();
    daemon.check_observation(&id).await.unwrap();

    // Storing the snapshot again drops its mark, not its AppShot.
    let mut snapshots = daemon.snapshots.lock().await;
    let copy = snapshots.get(&id).unwrap().clone();
    snapshots.store(copy);
    let mut plain = snapshot(None, vec![]);
    plain.snapshot_id = "unscoped".into();
    snapshots.store(plain);
    drop(snapshots);

    let code = async |id: &str| daemon.check_observation(id).await.map_err(|e| e.code);
    assert_eq!(code(&id).await, Err("SnapshotStale"));
    assert_eq!(code("evicted").await, Err("SnapshotStale"));
    assert_eq!(code("unscoped").await, Ok(()));
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_read_leaves_the_last_valid_snapshot_current() {
    let backend = Faulty::new();
    let daemon = Arc::new(backend.daemon());
    let valid = observe(&daemon, EXACT).await;
    let reading = tokio::spawn({
        let daemon = daemon.clone();
        async move { daemon.handle(capture(EXACT)).await }
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    cancel(&daemon).await;
    assert_eq!(refusal(&reading.await.unwrap()), "SKY_CUA_TURN_CANCELLED");
    assert_eq!(
        backend.world().retained,
        std::slice::from_ref(&valid.action_snapshot.snapshot_id)
    );
    assert_eq!(backend.artifacts(), 1);
    assert!(matches!(
        daemon.handle(click(&valid)).await,
        ServiceResponse::MacAction { .. }
    ));
    std::fs::remove_dir_all(backend.dir).unwrap();
}

async fn cancel(daemon: &ServiceDaemon) {
    let request = ServiceRequest::CancelTurn {
        session_id: "ours".into(),
        turn_id: "read".into(),
        reason: "stop".into(),
    };
    daemon.handle(request).await;
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_request_starts_no_further_read() {
    let restart: Change = |w| w.marks[0].started_at += 1;
    for fault in [Fault::Between(restart), Fault::Between(World::paint)] {
        let backend = Faulty::new();
        let daemon = backend.daemon();
        for _ in 0..3 {
            backend.fault(fault.clone());
        }
        let (reply, ()) = tokio::join!(daemon.handle(capture(EXACT)), async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            cancel(&daemon).await;
        });
        assert_eq!(refusal(&reply), "SKY_CUA_TURN_CANCELLED", "{fault:?}");
        assert_eq!(backend.world().reads, 1, "{fault:?}");
        assert!(backend.world().retained.is_empty(), "{fault:?}");
        assert_eq!(backend.artifacts(), 0, "{fault:?}");
        std::fs::remove_dir_all(backend.dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_raise_is_reported_once_by_the_next_published_read() {
    let restart: Change = |w| w.marks[0].started_at += 1;
    let reported = |shot: &AppShotEnvelope| {
        let raises = shot.diagnostics.iter();
        raises.filter(|d| d.code == "WindowOrderChanged").count()
    };
    let failed: Change = |_| {};
    let cases = [
        // One discarded read inside a request that succeeds.
        (vec![Fault::Between(restart)], None, false, None, 2),
        (
            vec![Fault::Between(restart); 3],
            None,
            false,
            Some("SnapshotStale"),
            3,
        ),
        (
            vec![Fault::Between(restart), Fault::Capture(failed)],
            None,
            false,
            Some("CaptureSourceGeometryMissing"),
            2,
        ),
        // The last check before publication.
        (vec![], Some(restart), false, Some("SnapshotStale"), 1),
        (vec![], None, true, Some("SKY_CUA_TURN_CANCELLED"), 1),
    ];
    for (faults, on_sample, cancelled, expected, reads) in cases {
        let case = format!("{faults:?} {cancelled} {expected:?}");
        let backend = Faulty::new();
        let daemon = backend.daemon();
        {
            let mut world = backend.world();
            world.faults = faults.into();
            world.on_sample = on_sample;
            world.raised.push(DiagnosticEntry {
                code: "WindowOrderChanged".into(),
                message: "raised".into(),
                details: None,
            });
        }
        let (reply, ()) = tokio::join!(daemon.handle(capture(EXACT)), async {
            if cancelled {
                tokio::time::sleep(Duration::from_millis(60)).await;
                cancel(&daemon).await;
            }
        });
        assert_eq!(backend.world().reads, reads, "{case}");
        let mut reports = vec![];
        if let Some(code) = expected {
            assert_eq!(refusal(&reply), code, "{case}");
        } else if let ServiceResponse::AppShotCapture { result } = reply {
            reports.push(reported(&result.appshot.unwrap()));
        }
        for _ in reports.len()..2 {
            reports.push(reported(&observe(&daemon, EXACT).await));
        }
        assert_eq!(reports, [1, 0], "{case}");
        std::fs::remove_dir_all(backend.dir).unwrap();
    }
}
