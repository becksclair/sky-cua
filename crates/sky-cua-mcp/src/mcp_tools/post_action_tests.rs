use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::{Value, json};
use sky_cua_platform::model::{
    ActionOutcome, AppShotAccessibilityStatus, AppShotActionSnapshot, AppShotApplication,
    AppShotCapture, AppShotCaptureResult, AppShotConsistency, AppShotCoverage, AppShotEnvelope,
    AppShotImage, AppShotRejectionReason, AppShotRequired, AppShotTrigger, CaptureBackendKind,
    CaptureScope, ContentPersistence, ContentRef, ContentSource, CoordinateSpace, DiagnosticEntry,
    MacEffectOutcome, MacEffectReceipt, MacSequenceEvidence, MacSequenceReceipt, MacSequenceStop,
    ObservationCause, ObservationConfidence, ObservationReuse, ObservationStatus, PixelSize, RectF,
    ServiceRequest, ServiceResponse,
};

use super::{
    DesktopLaunchSurface, DesktopObservationCache, McpProcessConfig, McpService, McpToolRegistry,
    build_tool_registry, handle_session_tool_call,
};
use crate::heuristics::HeuristicsRegistry;
use crate::mcp_server::ModelSessionInfo;

struct FakeMacService {
    mac_session: Option<String>,
    cancelled: Cell<bool>,
    observations: DesktopObservationCache,
    requests: RefCell<Vec<ServiceRequest>>,
    responses: RefCell<VecDeque<anyhow::Result<ServiceResponse>>>,
    clock_ms: Cell<u64>,
    sleeps_ms: RefCell<Vec<u64>>,
    call_durations_ms: RefCell<VecDeque<u64>>,
    cancel_on_sleep: Cell<Option<usize>>,
    cancel_after_call: Cell<Option<usize>>,
}

impl FakeMacService {
    fn macos(responses: impl IntoIterator<Item = anyhow::Result<ServiceResponse>>) -> Self {
        Self {
            mac_session: Some("mcp-conn-1".to_string()),
            cancelled: Cell::new(false),
            observations: DesktopObservationCache::default(),
            requests: RefCell::new(Vec::new()),
            responses: RefCell::new(responses.into_iter().collect()),
            clock_ms: Cell::new(0),
            sleeps_ms: RefCell::new(Vec::new()),
            call_durations_ms: RefCell::new(VecDeque::new()),
            cancel_on_sleep: Cell::new(None),
            cancel_after_call: Cell::new(None),
        }
    }

    fn non_macos(responses: impl IntoIterator<Item = anyhow::Result<ServiceResponse>>) -> Self {
        Self {
            mac_session: None,
            cancelled: Cell::new(false),
            observations: DesktopObservationCache::default(),
            requests: RefCell::new(Vec::new()),
            responses: RefCell::new(responses.into_iter().collect()),
            clock_ms: Cell::new(0),
            sleeps_ms: RefCell::new(Vec::new()),
            call_durations_ms: RefCell::new(VecDeque::new()),
            cancel_on_sleep: Cell::new(None),
            cancel_after_call: Cell::new(None),
        }
    }

    fn with_call_durations(self, durations: impl IntoIterator<Item = u64>) -> Self {
        *self.call_durations_ms.borrow_mut() = durations.into_iter().collect();
        self
    }

    fn cancel_during_sleep(self, sleep_index: usize) -> Self {
        self.cancel_on_sleep.set(Some(sleep_index));
        self
    }

    fn cancel_after_request(self, request_index: usize) -> Self {
        self.cancel_after_call.set(Some(request_index));
        self
    }

    fn take_requests(&self) -> Vec<ServiceRequest> {
        self.requests.take()
    }

    fn take_sleeps(&self) -> Vec<u64> {
        self.sleeps_ms.take()
    }
}

impl McpService for FakeMacService {
    fn call(&self, request: &ServiceRequest) -> anyhow::Result<ServiceResponse> {
        let call_index = self.requests.borrow().len();
        self.requests.borrow_mut().push(request.clone());
        let cost = self.call_durations_ms.borrow_mut().pop_front().unwrap_or(0);
        self.clock_ms.set(self.clock_ms.get().saturating_add(cost));
        let mut response = self
            .responses
            .borrow_mut()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("fake service response queue exhausted"))??;
        if let (
            ServiceRequest::MacAction {
                context,
                snapshot_id,
                ..
            },
            ServiceResponse::MacAction {
                session_id,
                turn_id,
                snapshot_id: resp_snapshot,
                ..
            },
        ) = (request, &mut response)
        {
            if session_id.is_empty() {
                *session_id = context.session_id.clone();
            }
            if turn_id.is_empty() {
                *turn_id = context.turn_id.clone();
            }
            if resp_snapshot.is_empty() {
                *resp_snapshot = snapshot_id.clone();
            }
        }
        if let (
            ServiceRequest::MacSequence { context, plan },
            ServiceResponse::MacSequence {
                session_id,
                turn_id,
                snapshot_id: resp_snapshot,
                ..
            },
        ) = (request, &mut response)
        {
            if session_id.is_empty() {
                *session_id = context.session_id.clone();
            }
            if turn_id.is_empty() {
                *turn_id = context.turn_id.clone();
            }
            if resp_snapshot.is_empty() {
                *resp_snapshot = plan.snapshot_id.clone();
            }
        }
        if self.cancel_after_call.get() == Some(call_index) {
            self.cancelled.set(true);
        }
        Ok(response)
    }

    fn mac_session(&self) -> Option<String> {
        self.mac_session.clone()
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }

    fn desktop_observations(&self) -> Option<&DesktopObservationCache> {
        self.mac_session.as_ref().map(|_| &self.observations)
    }

    fn now_ms(&self) -> u64 {
        self.clock_ms.get()
    }

    fn unix_now_ms(&self) -> u64 {
        1_800_000_000_000 + self.clock_ms.get()
    }

    fn sleep_cancellable_ms(&self, duration_ms: u64) -> bool {
        let sleep_index = self.sleeps_ms.borrow().len();
        self.sleeps_ms.borrow_mut().push(duration_ms);
        if self.is_cancelled() {
            return false;
        }
        if self.cancel_on_sleep.get() == Some(sleep_index) {
            self.cancelled.set(true);
            return false;
        }
        self.clock_ms
            .set(self.clock_ms.get().saturating_add(duration_ms));
        true
    }
}

struct TempImage(PathBuf);

impl TempImage {
    fn new(bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-cua-post-action-{}-{}.png",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, bytes).expect("write temp image");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempImage {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn mac_registry(images: bool) -> (McpToolRegistry, ModelSessionInfo, HeuristicsRegistry) {
    let model = ModelSessionInfo {
        supports_images: Some(images),
    };
    let process = McpProcessConfig {
        browse: false,
        browser_eval_enabled: false,
        browser_ranking_enabled: false,
        surfaces: sky_cua_platform::config::AgentSurfacePolicy::default(),
        model_supports_images_override: None,
        desktop_launch: DesktopLaunchSurface::MacosBundle { enabled: false },
        diagnostics: Vec::new(),
    };
    let registry = build_tool_registry(&process, &model);
    let heuristics = HeuristicsRegistry::load_from_repo().expect("heuristics");
    (registry, model, heuristics)
}

fn non_mac_registry(images: bool) -> (McpToolRegistry, ModelSessionInfo, HeuristicsRegistry) {
    let model = ModelSessionInfo {
        supports_images: Some(images),
    };
    let process = McpProcessConfig {
        browse: false,
        browser_eval_enabled: false,
        browser_ranking_enabled: false,
        surfaces: sky_cua_platform::config::AgentSurfacePolicy::default(),
        model_supports_images_override: None,
        desktop_launch: DesktopLaunchSurface::IsolatedCommand,
        diagnostics: Vec::new(),
    };
    let registry = build_tool_registry(&process, &model);
    let heuristics = HeuristicsRegistry::load_from_repo().expect("heuristics");
    (registry, model, heuristics)
}

fn routine_unverified_observation() -> ObservationStatus {
    ObservationStatus {
        confidence: ObservationConfidence::Unverified,
        reuse: ObservationReuse::Revalidate,
        causes: vec![
            ObservationCause::FrameFenceUnavailable,
            ObservationCause::SemanticsUnconfirmed,
        ],
        rejected: Vec::new(),
    }
}

struct ShotSpec<'a> {
    appshot_id: &'a str,
    snapshot_id: &'a str,
    pid: u32,
    window_id: &'a str,
    title: &'a str,
    sha256: &'a str,
}

fn make_appshot(spec: ShotSpec<'_>, image_path: &Path, elements: Value) -> ServiceResponse {
    let ShotSpec {
        appshot_id,
        snapshot_id,
        pid,
        window_id,
        title,
        sha256,
    } = spec;
    let element_count = elements.as_array().map_or(0, Vec::len) as u64;
    ServiceResponse::AppShotCapture {
        result: Box::new(AppShotCaptureResult {
            request_id: format!("req-{appshot_id}"),
            application: AppShotApplication {
                name: "Fixture".into(),
                app_id: Some("com.example.Fixture".into()),
                desktop_file_id: None,
                pid: Some(pid),
                window_id: Some(window_id.into()),
                window_title: Some(title.into()),
            },
            image: AppShotImage {
                path: image_path.display().to_string(),
                mime_type: "image/png".into(),
                size_bytes: 3,
                dimensions: PixelSize {
                    width: 64,
                    height: 64,
                },
            },
            ax_status: AppShotAccessibilityStatus::Available,
            ax_text: Some(title.into()),
            capture_scope: CaptureScope::Window,
            capture_backend: CaptureBackendKind::ScreenCaptureKit,
            image_backend: Some(CaptureBackendKind::ScreenCaptureKit),
            display: None,
            diagnostics: Vec::new(),
            appshot: Some(Box::new(AppShotEnvelope {
                appshot_id: appshot_id.into(),
                trigger: AppShotTrigger::Observe,
                captured_at: Utc::now(),
                consistency: AppShotConsistency::Partial,
                capture: AppShotCapture::Desktop {
                    app_id: "com.example.Fixture".into(),
                    window_id: window_id.into(),
                    title: Some(title.into()),
                    bounds: RectF {
                        x: 0.0,
                        y: 0.0,
                        width: 64.0,
                        height: 64.0,
                        space: CoordinateSpace::DesktopLogical,
                    },
                    semantic_projection: json!({
                        "elements": elements,
                        "focused_app": { "app_id": "com.example.Fixture", "pid": pid },
                        "accessibility": "available",
                    }),
                },
                image: ContentRef {
                    content_id: format!("img-{appshot_id}"),
                    device_id: None,
                    link_epoch: None,
                    mime_type: "image/png".into(),
                    filename: Some("shot.png".into()),
                    size_bytes: 3,
                    sha256: sha256.into(),
                    source: ContentSource::HostPrivateArtifact,
                    expires_at_ms: Some(1_000),
                    persistence: ContentPersistence::Temporary,
                },
                action_snapshot: AppShotActionSnapshot {
                    snapshot_id: snapshot_id.into(),
                    session_id: Some("mcp-conn-1".into()),
                    subject_generation: None,
                },
                coverage: AppShotCoverage {
                    pixels_complete: true,
                    semantics_complete: true,
                    secure_regions_redacted: false,
                    projection_truncated: false,
                    total_semantic_nodes: Some(element_count),
                    projected_semantic_nodes: Some(element_count),
                },
                capability_profile_id: "desktop:macos".into(),
                observation: Some(routine_unverified_observation()),
                diagnostics: vec![DiagnosticEntry {
                    code: "DesktopCaptureFenceUnavailable".into(),
                    message: "sampled separately without preview".into(),
                    details: None,
                }],
            })),
        }),
    }
}

fn completed_outcome(message: &str) -> ActionOutcome {
    ActionOutcome {
        success: true,
        message: message.into(),
        code: "Completed".into(),
        diagnostics: Vec::new(),
        agent_cursor: None,
    }
}

fn observe_window(
    service: &FakeMacService,
    registry: &McpToolRegistry,
    model: &ModelSessionInfo,
    heuristics: &HeuristicsRegistry,
    pid: u32,
    window_id: &str,
) -> Value {
    handle_session_tool_call(
        service,
        heuristics,
        model,
        registry,
        "observe",
        json!({"surface": "desktop", "pid": pid, "window_id": window_id}),
    )
    .expect("observe")
}

#[test]
fn macos_action_returns_changed_control_diff_without_image_and_feeds_next_action() {
    let img = TempImage::new(b"png");
    let before = make_appshot(
        ShotSpec {
            appshot_id: "shot-1",
            snapshot_id: "snap-1",
            pid: 42,
            window_id: "100",
            title: "Counter",
            sha256: "aaaa",
        },
        img.path(),
        json!([
            {"element_index": 0, "role": "button", "name": "Increment", "state_flags": ["enabled"]},
            {"element_index": 1, "role": "static_text", "name": "Count", "value": "0", "state_flags": ["enabled"]}
        ]),
    );
    let after_first = make_appshot(
        ShotSpec {
            appshot_id: "shot-2",
            snapshot_id: "snap-2",
            pid: 42,
            window_id: "100",
            title: "Counter",
            sha256: "bbbb",
        },
        img.path(),
        json!([
            {"element_index": 0, "role": "button", "name": "Increment", "state_flags": ["enabled"]},
            {"element_index": 1, "role": "static_text", "name": "Count", "value": "1", "state_flags": ["enabled"]},
            {"element_index": 2, "role": "button", "name": "Reset", "state_flags": ["enabled"]}
        ]),
    );
    let after_second = make_appshot(
        ShotSpec {
            appshot_id: "shot-3",
            snapshot_id: "snap-3",
            pid: 42,
            window_id: "100",
            title: "Counter",
            sha256: "cccc",
        },
        img.path(),
        json!([
            {"element_index": 0, "role": "button", "name": "Increment", "state_flags": ["enabled"]},
            {"element_index": 1, "role": "static_text", "name": "Count", "value": "0", "state_flags": ["enabled"]}
        ]),
    );
    let service = FakeMacService::macos([
        Ok(before),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated the element through macOS Accessibility."),
        }),
        Ok(after_first),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated the element through macOS Accessibility."),
        }),
        Ok(after_second),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    let obs = observe_window(&service, &registry, &model, &heuristics, 42, "100");
    assert_eq!(obs["isError"], false);

    let first = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("first action");

    assert_eq!(first["isError"], false);
    let content = first["content"].as_array().expect("content");
    assert_eq!(content.len(), 1, "controls explained the result: no image");
    let text = content[0]["text"].as_str().expect("text");
    assert!(text.contains("appshot_id=shot-2"));
    assert!(text.contains("snapshot_id=snap-2"));
    assert!(text.contains("Observation update (changed)"));
    assert!(text.contains("Count"));
    assert!(text.contains("\"1\""));
    assert!(text.contains("Reset"));
    assert!(
        !text.to_ascii_lowercase().contains("verified"),
        "unchecked action must never claim verified: {text}"
    );

    let update = &first["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], true);
    assert_eq!(update["status"], "changed");
    assert_eq!(update["mode"], "diff");
    assert_eq!(update["appshot_id"], "shot-2");
    assert_eq!(update["snapshot_id"], "snap-2");
    assert_eq!(update["image_attached"], false);
    assert_eq!(update["changed"][0]["element_index"], 1);
    assert_eq!(update["changed"][0]["value"], "1");
    assert_eq!(update["added"][0]["element_index"], 2);
    assert_eq!(update["added"][0]["name"], "Reset");

    // Use fresh IDs and added element_index directly in the next action.
    let second = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": update["appshot_id"],
            "snapshot_id": update["snapshot_id"],
            "element_index": update["added"][0]["element_index"]
        }),
    )
    .expect("second action");
    assert_eq!(second["isError"], false);
    let update2 = &second["structuredContent"]["result"]["observation_update"];
    assert_eq!(update2["appshot_id"], "shot-3");
    assert_eq!(update2["removed"][0]["previous_element_index"], 2);
    assert_eq!(update2["removed"][0]["name"], "Reset");

    let requests = service.take_requests();
    assert_eq!(requests.len(), 5);
    assert!(matches!(requests[0], ServiceRequest::MacAppShot { .. }));
    assert!(matches!(requests[1], ServiceRequest::ExecuteAction { .. }));
    assert!(matches!(
        &requests[2],
        ServiceRequest::MacAppShot {
            context,
            target: Some(t),
            frontmost: false,
            ..
        } if context.session_id == "mcp-conn-1" && t.pid == 42 && t.window_id == "100"
    ));
    assert!(matches!(
        &requests[3],
        ServiceRequest::ExecuteAction { request }
            if request.appshot_id.as_deref() == Some("shot-2")
                && request.snapshot_id.as_deref() == Some("snap-2")
                && request.element_index == Some(2)
                && request.arguments.get("include_observation").is_none()
    ));
    assert!(matches!(requests[4], ServiceRequest::MacAppShot { .. }));
}

#[test]
fn macos_action_reports_nothing_visible_changed_without_image() {
    let img = TempImage::new(b"same");
    let elements = json!([
        {"element_index": 0, "role": "button", "name": "Apply", "state_flags": ["enabled"]}
    ]);
    let same_shot = |appshot_id, snapshot_id| {
        make_appshot(
            ShotSpec {
                appshot_id,
                snapshot_id,
                pid: 42,
                window_id: "100",
                title: "Prefs",
                sha256: "same-digest",
            },
            img.path(),
            elements.clone(),
        )
    };
    let service = FakeMacService::macos([
        Ok(same_shot("shot-1", "snap-1")),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Clicked"),
        }),
        Ok(same_shot("shot-2", "snap-2")),
        Ok(same_shot("shot-3", "snap-3")),
        Ok(same_shot("shot-4", "snap-4")),
        Ok(same_shot("shot-5", "snap-5")),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_pointer",
        json!({
            "operation": "click",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "x": 10,
            "y": 10
        }),
    )
    .expect("click");

    assert_eq!(result["isError"], false);
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Nothing visible changed"));
    assert!(text.contains("700 ms"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["status"], "unchanged");
    assert_eq!(update["appshot_id"], "shot-5");
    assert_eq!(update["snapshot_id"], "snap-5");
    assert_eq!(update["pixels_changed"], false);
    assert_eq!(update["controls_changed"], false);
    assert_eq!(update["image_attached"], false);
    assert_eq!(update["waited_ms"], 700);
    assert_eq!(update["captures"], 4);
    assert_eq!(service.take_sleeps(), [100, 200, 400]);
}

#[test]
fn macos_action_attaches_image_when_pixels_change_without_control_changes() {
    let img = TempImage::new(b"canvas-bytes");
    let elements = json!([
        {"element_index": 0, "role": "group", "name": "Canvas", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Draw",
                sha256: "digest-before",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Clicked"),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "Draw",
                sha256: "digest-after",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "Draw",
                sha256: "digest-after",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_pointer",
        json!({
            "operation": "click",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "x": 20,
            "y": 20
        }),
    )
    .expect("click");

    let blocks = result["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    let text = blocks[0]["text"].as_str().unwrap();
    assert!(text.contains("pixels changed"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["status"], "changed");
    assert_eq!(update["appshot_id"], "shot-3");
    assert_eq!(update["pixels_changed"], true);
    assert_eq!(update["controls_changed"], false);
    assert_eq!(update["image_attached"], true);
    assert_eq!(update["captures"], 2);
    assert_eq!(update["waited_ms"], 100);
    assert_eq!(service.take_sleeps(), [100]);
}

#[test]
fn macos_action_attaches_image_on_partial_tree_or_disagreement_diagnostics() {
    type AppShotEdit = fn(&mut AppShotEnvelope);

    let img = TempImage::new(b"partial-png");
    let cases: [(&str, AppShotEdit); 2] = [
        ("timed_out_tree", |shot: &mut AppShotEnvelope| {
            shot.coverage.semantics_complete = false;
            shot.diagnostics.push(DiagnosticEntry {
                code: "AccessibilityTreeTimedOut".into(),
                message: "timed out".into(),
                details: None,
            });
        }),
        ("pixels_ax_disagree", |shot: &mut AppShotEnvelope| {
            shot.observation = Some(ObservationStatus {
                confidence: ObservationConfidence::Unverified,
                reuse: ObservationReuse::Revalidate,
                causes: vec![ObservationCause::EffectUnconfirmed],
                rejected: Vec::new(),
            });
        }),
    ];
    for (label, mutate_after) in cases {
        let before = make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Go", "value": "0"}]),
        );
        let mut after = make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "bbb",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Go", "value": "1"}]),
        );
        if let ServiceResponse::AppShotCapture { result } = &mut after {
            mutate_after(result.appshot.as_mut().unwrap());
        }
        let service = FakeMacService::macos([
            Ok(before),
            Ok(ServiceResponse::ExecuteAction {
                outcome: completed_outcome("Activated"),
            }),
            Ok(after),
        ]);
        let (registry, model, heuristics) = mac_registry(true);

        observe_window(&service, &registry, &model, &heuristics, 42, "100");
        let result = handle_session_tool_call(
            &service,
            &heuristics,
            &model,
            &registry,
            "desktop_action",
            json!({
                "operation": "activate",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "element_index": 0
            }),
        )
        .expect(label);

        let blocks = result["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2, "{label} should attach image");
        assert_eq!(blocks[1]["type"], "image", "{label}");
        assert_eq!(
            result["structuredContent"]["result"]["observation_update"]["image_attached"], true,
            "{label}"
        );
    }
}

#[test]
fn macos_action_sends_compact_current_list_when_unchanged_controls_shift_indices() {
    let img = TempImage::new(b"png");
    let before = make_appshot(
        ShotSpec {
            appshot_id: "shot-1",
            snapshot_id: "snap-1",
            pid: 42,
            window_id: "100",
            title: "Editor",
            sha256: "aaa",
        },
        img.path(),
        json!([
            {"element_index": 0, "role": "button", "name": "Toggle Banner", "state_flags": ["enabled"]},
            {"element_index": 1, "role": "button", "name": "Save", "state_flags": ["enabled"]},
            {"element_index": 2, "role": "button", "name": "Cancel", "state_flags": ["enabled"]}
        ]),
    );
    let after = make_appshot(
        ShotSpec {
            appshot_id: "shot-2",
            snapshot_id: "snap-2",
            pid: 42,
            window_id: "100",
            title: "Editor",
            sha256: "bbb",
        },
        img.path(),
        json!([
            {"element_index": 0, "role": "button", "name": "Toggle Banner", "state_flags": ["enabled"]},
            {"element_index": 1, "role": "static_text", "name": "Banner", "value": "Unsaved", "state_flags": ["enabled"]},
            {"element_index": 2, "role": "button", "name": "Save", "state_flags": ["enabled"]},
            {"element_index": 3, "role": "button", "name": "Cancel", "state_flags": ["enabled"]}
        ]),
    );
    let service = FakeMacService::macos([
        Ok(before),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(after),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("activate");

    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("indices shifted"));
    assert!(text.contains("[2] role=button name=\"Save\""));
    assert!(text.contains("[3] role=button name=\"Cancel\""));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["mode"], "current_list");
    assert_eq!(update["list_reason"], "indices_shifted");
    assert_eq!(update["controls"].as_array().unwrap().len(), 4);
    assert_eq!(update["controls"][2]["element_index"], 2);
    assert_eq!(update["controls"][2]["name"], "Save");
}

#[test]
fn macos_action_sends_bounded_current_list_on_large_change_and_reports_omissions() {
    let img = TempImage::new(b"png");
    let before_elements: Vec<Value> = (0..50)
        .map(|i| json!({"element_index": i, "role": "button", "name": format!("Item {i}"), "value": "old"}))
        .collect();
    let after_elements: Vec<Value> = (0..50)
        .map(|i| json!({"element_index": i, "role": "button", "name": format!("Item {i}"), "value": if i < 20 { "new" } else { "old" }}))
        .collect();
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "List",
                sha256: "aaa",
            },
            img.path(),
            Value::Array(before_elements),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "List",
                sha256: "bbb",
            },
            img.path(),
            Value::Array(after_elements),
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("activate");

    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("large change"));
    assert!(text.contains("Omitted 10 control(s)"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["mode"], "current_list");
    assert_eq!(update["list_reason"], "large_change");
    assert_eq!(update["controls"].as_array().unwrap().len(), 40);
    assert_eq!(update["omitted_controls"], 10);
    assert_eq!(update["truncated"], true);
}

#[test]
fn macos_action_opt_out_skips_post_action_capture_and_sends_action_once() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "OK"}]),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0,
            "include_observation": false
        }),
    )
    .expect("opt-out activate");

    assert_eq!(result["isError"], false);
    assert!(
        result["structuredContent"]["result"]
            .get("observation_update")
            .is_none()
    );
    let requests = service.take_requests();
    assert_eq!(requests.len(), 2, "observe + one action, no extra capture");
    assert!(matches!(
        &requests[1],
        ServiceRequest::ExecuteAction { request }
            if request.arguments.get("include_observation").is_none()
    ));
}

#[test]
fn failed_post_action_update_never_turns_completed_action_into_error_or_repeats_it() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "OK"}]),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(ServiceResponse::Error {
            ok: false,
            code: "SKY_CUA_DEADLINE_EXCEEDED".into(),
            message: "capture deadline expired".into(),
            session_id: Some("mcp-conn-1".into()),
            turn_id: None,
            retry: Some("never".into()),
        }),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("completed action despite update timeout");

    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"]["result"]["success"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Activated"));
    assert!(text.contains("observe(surface=\"desktop\")"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], false);
    assert_eq!(update["reason"], "timed_out");

    let requests = service.take_requests();
    let action_count = requests
        .iter()
        .filter(|req| matches!(req, ServiceRequest::ExecuteAction { .. }))
        .count();
    assert_eq!(action_count, 1, "action must be sent exactly once");
}

#[test]
fn uncertain_action_stays_error_even_when_post_action_update_succeeds() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Submit", "value": "idle"}]),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: ActionOutcome {
                success: false,
                message: "Outcome unknown after write".into(),
                code: "CuaActionOutcomeUnknown".into(),
                diagnostics: Vec::new(),
                agent_cursor: None,
            },
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "bbb",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Submit", "value": "sent"}]),
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("uncertain action");

    assert_eq!(result["isError"], true, "uncertain outcome must stay error");
    assert_eq!(
        result["structuredContent"]["result"]["code"],
        "CuaActionOutcomeUnknown"
    );
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], true);
    assert_eq!(update["appshot_id"], "shot-2");
    assert_eq!(update["status"], "changed");
    assert_eq!(service.take_requests().len(), 3);
}

#[test]
fn refusal_before_input_does_not_capture_new_observation() {
    let img = TempImage::new(b"png");
    // Case 1: ActionOutcome refusal before input (e.g. SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE)
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "OK"}]),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: ActionOutcome {
                success: false,
                message: "Refused before input".into(),
                code: "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE".into(),
                diagnostics: Vec::new(),
                agent_cursor: None,
            },
        }),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let refused = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_pointer",
        json!({
            "operation": "click",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "x": 5,
            "y": 5,
            "background_only": true
        }),
    )
    .expect("refused click");

    assert_eq!(refused["isError"], true);
    assert!(
        refused["structuredContent"]["result"]
            .get("observation_update")
            .is_none()
    );
    assert_eq!(
        service.take_requests().len(),
        2,
        "no capture after refusal before input"
    );

    // Case 2: AppShotRequired refusal already carries fresh_appshot; no second capture.
    let fresh = match make_appshot(
        ShotSpec {
            appshot_id: "shot-fresh",
            snapshot_id: "snap-fresh",
            pid: 42,
            window_id: "100",
            title: "App",
            sha256: "bbb",
        },
        img.path(),
        json!([]),
    ) {
        ServiceResponse::AppShotCapture { result } => result.appshot.unwrap(),
        _ => unreachable!(),
    };
    let service2 = FakeMacService::macos([Ok(ServiceResponse::AppShotRequired {
        rejection: Box::new(AppShotRequired {
            code: "AppShotRequired".into(),
            reason: AppShotRejectionReason::Stale,
            message: "stale".into(),
            fresh_appshot: fresh,
        }),
    })]);
    let stale_reply = handle_session_tool_call(
        &service2,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-old",
            "snapshot_id": "snap-old",
            "element_index": 0
        }),
    )
    .expect("stale refusal");
    assert_eq!(stale_reply["isError"], true);
    assert_eq!(service2.take_requests().len(), 1);
}

#[test]
fn follow_up_to_a_background_only_action_takes_no_presence_hold() {
    let img = TempImage::new(b"png");
    let shot = |appshot_id, snapshot_id| {
        make_appshot(
            ShotSpec {
                appshot_id,
                snapshot_id,
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: appshot_id,
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "OK"}]),
        )
    };
    for strict in [true, false] {
        let service = FakeMacService::macos([
            Ok(shot("shot-1", "snap-1")),
            Ok(ServiceResponse::ExecuteAction {
                outcome: completed_outcome("Typed"),
            }),
            Ok(shot("shot-2", "snap-2")),
        ]);
        let (registry, model, heuristics) = mac_registry(true);
        observe_window(&service, &registry, &model, &heuristics, 42, "100");
        handle_session_tool_call(
            &service,
            &heuristics,
            &model,
            &registry,
            "desktop_keyboard",
            json!({
                "operation": "press_key",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "key": "x",
                "background_only": strict
            }),
        )
        .expect("key press");

        let requests = service.take_requests();
        let flags: Vec<bool> = requests
            .iter()
            .filter_map(|request| match request {
                ServiceRequest::MacAppShot {
                    background_only, ..
                } => Some(*background_only),
                _ => None,
            })
            .collect();
        assert!(!flags[0], "observe is an ordinary read");
        assert!(flags.len() > 1 && flags[1..].iter().all(|flag| *flag == strict));
    }
}

#[test]
fn closed_window_does_not_guess_new_target_and_asks_for_observation() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Dialog",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Close"}]),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(ServiceResponse::Error {
            ok: false,
            code: "InvalidRequest".into(),
            message: "no desktop window matched window_id 100; original window has closed".into(),
            session_id: Some("mcp-conn-1".into()),
            turn_id: None,
            retry: Some("never".into()),
        }),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("closed window action");

    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("closed"));
    assert!(text.contains("observe(surface=\"desktop\")"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], false);
    assert_eq!(update["reason"], "window_closed");

    let requests = service.take_requests();
    assert_eq!(requests.len(), 3, "must not retry with frontmost=true");
    assert!(matches!(
        &requests[2],
        ServiceRequest::MacAppShot {
            target: Some(t),
            frontmost: false,
            ..
        } if t.pid == 42 && t.window_id == "100"
    ));
}

#[test]
fn different_window_returned_is_reported_without_guessing_or_diffing() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Main",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Open"}]),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "200",
                title: "Other",
                sha256: "bbb",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Other"}]),
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("different window action");

    assert_eq!(result["isError"], false);
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], false);
    assert_eq!(update["reason"], "different_window");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("different window")
    );
}

#[test]
fn password_and_suppressed_text_stay_hidden_including_in_comparison() {
    let img = TempImage::new(b"png");
    let before = make_appshot(
        ShotSpec {
            appshot_id: "shot-1",
            snapshot_id: "snap-1",
            pid: 42,
            window_id: "100",
            title: "Login",
            sha256: "same",
        },
        img.path(),
        json!([
            {
                "element_index": 0,
                "role": "text_field",
                "name": "Password",
                "value": "old-secret-1",
                "state_flags": ["enabled", "password"],
                "text": {"character_count": 12, "content": "old-secret-1", "content_suppressed": true}
            },
            {
                "element_index": 1,
                "role": "text_field",
                "name": "Token",
                "value": "old-token-1",
                "state_flags": ["enabled"],
                "text": {"character_count": 11, "content": "old-token-1", "content_suppressed": true}
            }
        ]),
    );
    let after = make_appshot(
        ShotSpec {
            appshot_id: "shot-2",
            snapshot_id: "snap-2",
            pid: 42,
            window_id: "100",
            title: "Login",
            sha256: "same",
        },
        img.path(),
        json!([
            {
                "element_index": 0,
                "role": "text_field",
                "name": "Password",
                "value": "new-secret-2",
                "state_flags": ["enabled", "password"],
                "text": {"character_count": 12, "content": "new-secret-2", "content_suppressed": true}
            },
            {
                "element_index": 1,
                "role": "text_field",
                "name": "Token",
                "value": "new-token-2",
                "state_flags": ["enabled", "focused"],
                "text": {"character_count": 11, "content": "new-token-2", "content_suppressed": true}
            }
        ]),
    );
    let service = FakeMacService::macos([
        Ok(before),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Typed"),
        }),
        Ok(after),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_keyboard",
        json!({
            "operation": "type_text",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "text": "abc"
        }),
    )
    .expect("type text");

    let serialized = result.to_string();
    for secret in ["old-secret-1", "new-secret-2", "old-token-1", "new-token-2"] {
        assert!(
            !serialized.contains(secret),
            "suppressed/password text leaked: {secret}"
        );
    }
    let update = &result["structuredContent"]["result"]["observation_update"];
    // Password field whose only change was hidden text must not appear as changed.
    let changed = update["changed"].as_array().unwrap();
    assert_eq!(changed.len(), 1, "only Token's state change is reported");
    assert_eq!(changed[0]["element_index"], 1);
    assert_eq!(changed[0]["content_suppressed"], true);
    assert!(changed[0].get("value").is_none());
    assert!(changed[0].get("previous_value").is_none());
}

#[test]
fn model_without_image_support_never_receives_post_action_image() {
    let img = TempImage::new(b"secret-image-bytes");
    let elements = json!([{"element_index": 0, "role": "group", "name": "Canvas"}]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Canvas",
                sha256: "before",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Clicked"),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "Canvas",
                sha256: "after",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "Canvas",
                sha256: "after",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(false);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_pointer",
        json!({
            "operation": "click",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "x": 12,
            "y": 14
        }),
    )
    .expect("click without images");

    let blocks = result["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "text");
    assert!(
        blocks[0]["text"]
            .as_str()
            .unwrap()
            .contains("does not support images")
    );
    assert_eq!(
        result["structuredContent"]["result"]["observation_update"]["image_attached"],
        false
    );
}

#[test]
fn non_macos_service_keeps_unchanged_action_replies_and_schema() {
    let service = FakeMacService::non_macos([Ok(ServiceResponse::ExecuteAction {
        outcome: completed_outcome("Activated"),
    })]);
    let (registry, model, heuristics) = non_mac_registry(true);

    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("non-macos activate");

    assert_eq!(result["isError"], false);
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    assert!(
        result["structuredContent"]["result"]
            .get("observation_update")
            .is_none()
    );
    assert_eq!(service.take_requests().len(), 1);

    // Opt-out boolean is rejected on non-macOS schemas.
    assert!(
        registry
            .validate_arguments(
                "desktop_action",
                &json!({
                    "operation": "activate",
                    "appshot_id": "shot-1",
                    "snapshot_id": "snap-1",
                    "element_index": 0,
                    "include_observation": false
                })
            )
            .is_err()
    );
}

#[test]
fn checked_press_keeps_verified_receipt_and_attaches_fresh_observation() {
    let img = TempImage::new(b"png");
    let before = make_appshot(
        ShotSpec {
            appshot_id: "shot-1",
            snapshot_id: "snap-1",
            pid: 42,
            window_id: "100",
            title: "Step 0",
            sha256: "aaa",
        },
        img.path(),
        json!([{"element_index": 0, "role": "button", "name": "Next", "state_flags": ["enabled"]}]),
    );
    let after = make_appshot(
        ShotSpec {
            appshot_id: "shot-2",
            snapshot_id: "snap-2",
            pid: 42,
            window_id: "100",
            title: "Step 1",
            sha256: "bbb",
        },
        img.path(),
        json!([{"element_index": 0, "role": "button", "name": "Next", "state_flags": ["enabled"]}]),
    );
    let service = FakeMacService::macos([
        Ok(before),
        Ok(ServiceResponse::MacAction {
            session_id: String::new(),
            turn_id: String::new(),
            snapshot_id: String::new(),
            outcome: Box::new(completed_outcome("Pressed Next")),
            effect: Some(MacEffectReceipt {
                outcome: MacEffectOutcome::Verified,
                possible_write: true,
                revision: 2,
                reads: 1,
                fallback_reads: 0,
            }),
        }),
        Ok(after),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0,
            "effect": {"kind": "window_title", "expected": "Step 1"}
        }),
    )
    .expect("checked press");

    assert_eq!(result["isError"], false);
    assert_eq!(
        result["structuredContent"]["result"]["effect"]["outcome"],
        "verified"
    );
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], true);
    assert_eq!(update["status"], "changed");
    assert_eq!(update["appshot_id"], "shot-2");
    assert_eq!(update["snapshot_id"], "snap-2");
    assert_eq!(update["title"], "Step 1");
    assert_eq!(update["title_changed"], true);
    assert_eq!(update["image_attached"], false);
    assert_eq!(result["content"].as_array().unwrap().len(), 1);

    let requests = service.take_requests();
    assert_eq!(requests.len(), 3);
    assert!(matches!(requests[1], ServiceRequest::MacAction { .. }));
    assert!(matches!(requests[2], ServiceRequest::MacAppShot { .. }));
}

#[test]
fn cancellation_skips_starting_post_action_capture() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "OK"}]),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    service.cancelled.set(true);
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("cancelled after action");

    assert_eq!(result["isError"], false);
    assert!(
        result["structuredContent"]["result"]
            .get("observation_update")
            .is_none()
    );
    assert_eq!(service.take_requests().len(), 2);
}

#[test]
fn drag_between_observes_destination_window_and_notes_source_window() {
    let img = TempImage::new(b"png");
    let src = make_appshot(
        ShotSpec {
            appshot_id: "shot-src",
            snapshot_id: "snap-src",
            pid: 42,
            window_id: "100",
            title: "Source",
            sha256: "s1",
        },
        img.path(),
        json!([{"element_index": 0, "role": "list_item", "name": "Card"}]),
    );
    let dst_before = make_appshot(
        ShotSpec {
            appshot_id: "shot-dst-1",
            snapshot_id: "snap-dst-1",
            pid: 43,
            window_id: "200",
            title: "Destination",
            sha256: "d1",
        },
        img.path(),
        json!([{"element_index": 0, "role": "group", "name": "Drop Zone", "value": "0 items"}]),
    );
    let dst_after = make_appshot(
        ShotSpec {
            appshot_id: "shot-dst-2",
            snapshot_id: "snap-dst-2",
            pid: 43,
            window_id: "200",
            title: "Destination",
            sha256: "d2",
        },
        img.path(),
        json!([{"element_index": 0, "role": "group", "name": "Drop Zone", "value": "1 item"}]),
    );
    let service = FakeMacService::macos([
        Ok(src),
        Ok(dst_before),
        Ok(ServiceResponse::MacAction {
            session_id: String::new(),
            turn_id: String::new(),
            snapshot_id: String::new(),
            outcome: Box::new(completed_outcome("Dragged")),
            effect: None,
        }),
        Ok(dst_after),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    observe_window(&service, &registry, &model, &heuristics, 43, "200");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_pointer",
        json!({
            "operation": "drag_between",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-src",
            "snapshot_id": "snap-src",
            "from_x": 10,
            "from_y": 10,
            "to_x": 20,
            "to_y": 20,
            "destination": {
                "pid": 43,
                "window_id": "200",
                "appshot_id": "shot-dst-1",
                "snapshot_id": "snap-dst-1"
            }
        }),
    )
    .expect("drag_between");

    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("destination window 200"));
    assert!(text.contains("source window 100"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["window_id"], "200");
    assert_eq!(update["appshot_id"], "shot-dst-2");
    assert_eq!(update["changed"][0]["value"], "1 item");
}

fn activate_first_control(
    before: (&str, Value),
    after: (&str, Value),
) -> (Value, Vec<ServiceRequest>) {
    let img = TempImage::new(b"png");
    let shot = |appshot_id, snapshot_id, (sha256, elements): (&str, Value)| {
        make_appshot(
            ShotSpec {
                appshot_id,
                snapshot_id,
                pid: 42,
                window_id: "100",
                title: "Editor",
                sha256,
            },
            img.path(),
            elements,
        )
    };
    let service = FakeMacService::macos([
        Ok(shot("shot-1", "snap-1", before)),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(shot("shot-2", "snap-2", after)),
    ]);
    let (registry, model, heuristics) = mac_registry(true);
    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("activate");
    (result, service.take_requests())
}

#[test]
fn a_repeated_pid_and_window_id_must_match_the_observation_before_any_input() {
    let img = TempImage::new(b"png");
    let shot = |appshot_id, snapshot_id| {
        make_appshot(
            ShotSpec {
                appshot_id,
                snapshot_id,
                pid: 42,
                window_id: "100",
                title: "Editor",
                sha256: "aaaa",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Bold"}]),
        )
    };
    let service = FakeMacService::macos([
        Ok(shot("shot-1", "snap-1")),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(shot("shot-2", "snap-2")),
    ]);
    let (registry, model, heuristics) = mac_registry(true);
    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    service.take_requests();

    let activate = |(appshot_id, snapshot_id): (&str, &str), target: Value| {
        let mut arguments = json!({
            "operation": "activate",
            "appshot_id": appshot_id,
            "snapshot_id": snapshot_id,
            "element_index": 0
        });
        for (key, value) in target.as_object().expect("target") {
            arguments[key] = value.clone();
        }
        handle_session_tool_call(
            &service,
            &heuristics,
            &model,
            &registry,
            "desktop_action",
            arguments,
        )
        .expect("activate")
    };
    let observed = ("shot-1", "snap-1");
    for (ids, target) in [
        (observed, json!({"pid": 43, "window_id": "100"})),
        (observed, json!({"pid": 42, "window_id": "101"})),
        (observed, json!({"pid": 4_294_967_338_u64})),
        (
            ("shot-unknown", "snap-unknown"),
            json!({"pid": 42, "window_id": "100"}),
        ),
    ] {
        let refused = activate(ids, target.clone());
        assert_eq!(refused["isError"], true, "{target}");
        assert_eq!(
            refused["structuredContent"]["result"]["code"], "ObservationWindowMismatch",
            "{refused}"
        );
        assert!(service.take_requests().is_empty(), "{target}");
    }

    let accepted = activate(observed, json!({"pid": 42, "window_id": "100"}));
    assert_eq!(accepted["isError"], false, "{accepted}");
    let requests = service.take_requests();
    assert!(matches!(
        &requests[0],
        ServiceRequest::ExecuteAction { request }
            if request.arguments.get("pid").is_none()
                && request.arguments.get("window_id").is_none()
    ));
}

#[test]
fn a_dialog_behind_many_controls_survives_the_list_limit() {
    let row = |index: usize, number: usize| {
        json!({
            "element_index": index, "parent_index": null, "role": "button",
            "name": format!("Row {number}"), "state_flags": ["enabled"],
            "semantic_actions": ["click"]
        })
    };
    let before = (0..120).map(|n| row(n, n)).collect();
    // The dialog opens late in the tree and moves the last rows along.
    let mut after: Vec<Value> = (0..100).map(|n| row(n, n)).collect();
    after.push(json!({"element_index": 100, "parent_index": null, "role": "dialog", "name": "Delete file?", "state_flags": ["enabled"]}));
    after.push(json!({"element_index": 101, "parent_index": 100, "role": "button", "name": "Cancel", "state_flags": ["enabled"], "semantic_actions": ["click"]}));
    after.extend((100..120).map(|n| row(n + 2, n)));

    let (result, requests) =
        activate_first_control(("aaa", Value::Array(before)), ("bbb", Value::Array(after)));

    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("[100] role=dialog name=\"Delete file?\""));
    assert!(text.contains("[101] role=button name=\"Cancel\" state=enabled (new or changed)"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    let controls = update["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 40);
    assert_eq!(update["omitted_controls"], 82);
    let marked: Vec<_> = controls
        .iter()
        .filter(|control| control["new_or_changed"] == true)
        .map(|control| control["element_index"].as_u64().unwrap())
        .collect();
    assert_eq!(marked, [100, 101]);
    assert!(matches!(
        requests.last(),
        Some(ServiceRequest::MacAppShot { context, .. }) if context.deadline_ms == Some(5_000)
    ));
}

#[test]
fn an_edit_past_the_shown_text_still_counts_as_a_change() {
    let field = |tail: &str| {
        json!([
            {"element_index": 0, "role": "text_field", "name": "Body",
             "value": format!("{}{tail}", "a".repeat(400)), "state_flags": ["enabled"]}
        ])
    };

    let (result, _) = activate_first_control(("aaa", field("old")), ("bbb", field("new")));

    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["controls_changed"], true);
    assert_eq!(update["changed"][0]["element_index"], 0);
    assert_eq!(update["image_attached"], false);
}

#[test]
fn late_control_change_found_on_second_capture_stops_waiting_immediately() {
    let img = TempImage::new(b"png");
    let before_elements = json!([
        {"element_index": 0, "role": "button", "name": "Load", "state_flags": ["enabled"]},
        {"element_index": 1, "role": "static_text", "name": "Status", "value": "Idle", "state_flags": ["enabled"]}
    ]);
    let after_elements = json!([
        {"element_index": 0, "role": "button", "name": "Load", "state_flags": ["enabled"]},
        {"element_index": 1, "role": "static_text", "name": "Status", "value": "Ready", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            before_elements.clone(),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "aaa",
            },
            img.path(),
            before_elements,
        )),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "bbb",
            },
            img.path(),
            after_elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("activate");

    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(!text.to_ascii_lowercase().contains("verified"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["status"], "changed");
    assert_eq!(update["appshot_id"], "shot-3");
    assert_eq!(update["snapshot_id"], "snap-3");
    assert_eq!(update["captures"], 2);
    assert_eq!(update["waited_ms"], 100);
    assert_eq!(update["changed"][0]["value"], "Ready");
    assert_eq!(service.take_sleeps(), [100]);
    assert_eq!(service.take_requests().len(), 4);
}

#[test]
fn unchanged_wait_stops_when_one_second_limit_passes() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "role": "button", "name": "Apply", "state_flags": ["enabled"]}
    ]);
    let shot = |appshot_id, snapshot_id| {
        make_appshot(
            ShotSpec {
                appshot_id,
                snapshot_id,
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements.clone(),
        )
    };
    // Calls: observe(0ms), action(0ms), capture1(600ms), capture2(450ms) -> elapsed 1150ms >= 1000ms.
    let service = FakeMacService::macos([
        Ok(shot("shot-1", "snap-1")),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(shot("shot-2", "snap-2")),
        Ok(shot("shot-3", "snap-3")),
    ])
    .with_call_durations([0, 0, 600, 450]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("activate");

    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Nothing visible changed after 1150 ms (2 captures"));
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["status"], "unchanged");
    assert_eq!(update["appshot_id"], "shot-3");
    assert_eq!(update["captures"], 2);
    assert_eq!(update["waited_ms"], 1150);
    assert_eq!(service.take_sleeps(), [100]);
    assert_eq!(service.take_requests().len(), 4);
}

#[test]
fn pixel_only_change_blinking_back_takes_one_more_look_and_compares_against_original_baseline() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "role": "text_field", "name": "Note", "value": "hi", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Notes",
                sha256: "caret-off",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Clicked"),
        }),
        // Intermediate capture: caret blinked on (pixels changed only).
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "Notes",
                sha256: "caret-on",
            },
            img.path(),
            elements.clone(),
        )),
        // One more look: caret blinked back off (matches original baseline).
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "Notes",
                sha256: "caret-off",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_pointer",
        json!({
            "operation": "click",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "x": 5,
            "y": 5
        }),
    )
    .expect("click");

    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["status"], "unchanged");
    assert_eq!(update["pixels_changed"], false);
    assert_eq!(update["appshot_id"], "shot-3");
    assert_eq!(update["snapshot_id"], "snap-3");
    assert_eq!(update["captures"], 2);
    assert_eq!(update["waited_ms"], 100);
    assert_eq!(update["image_attached"], false);
    assert_eq!(service.take_sleeps(), [100]);
    assert_eq!(service.take_requests().len(), 4);
}

#[test]
fn verified_checked_press_and_uncertain_outcome_never_wait_for_extra_captures() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "role": "button", "name": "Next", "state_flags": ["enabled"]}
    ]);

    // 1) Verified checked press with unchanged capture still captures once.
    let verified_service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Step 1",
                sha256: "same",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::MacAction {
            session_id: String::new(),
            turn_id: String::new(),
            snapshot_id: String::new(),
            outcome: Box::new(completed_outcome("Pressed")),
            effect: Some(MacEffectReceipt {
                outcome: MacEffectOutcome::Verified,
                possible_write: true,
                revision: 2,
                reads: 1,
                fallback_reads: 0,
            }),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "Step 1",
                sha256: "same",
            },
            img.path(),
            elements.clone(),
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);
    observe_window(&verified_service, &registry, &model, &heuristics, 42, "100");
    let verified = handle_session_tool_call(
        &verified_service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0,
            "effect": {"kind": "window_title", "expected": "Step 1"}
        }),
    )
    .expect("verified press");
    let update = &verified["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["captures"], 1);
    assert_eq!(update["waited_ms"], 0);
    assert!(verified_service.take_sleeps().is_empty());
    assert_eq!(verified_service.take_requests().len(), 3);

    // 2) Uncertain action outcome with unchanged capture also captures once.
    let uncertain_service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: ActionOutcome {
                success: false,
                message: "Outcome unknown".into(),
                code: "CuaActionOutcomeUnknown".into(),
                diagnostics: Vec::new(),
                agent_cursor: None,
            },
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements,
        )),
    ]);
    observe_window(
        &uncertain_service,
        &registry,
        &model,
        &heuristics,
        42,
        "100",
    );
    let uncertain = handle_session_tool_call(
        &uncertain_service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("uncertain action");
    assert_eq!(uncertain["isError"], true);
    let update = &uncertain["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["captures"], 1);
    assert_eq!(update["waited_ms"], 0);
    assert!(uncertain_service.take_sleeps().is_empty());
    assert_eq!(uncertain_service.take_requests().len(), 3);
}

#[test]
fn cancellation_during_wait_pause_stops_before_second_capture() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "role": "button", "name": "Apply", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements,
        )),
    ])
    .cancel_during_sleep(0);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("cancelled during pause");

    assert_eq!(result["isError"], false);
    assert!(
        result["structuredContent"]["result"]
            .get("observation_update")
            .is_none()
    );
    assert_eq!(service.take_sleeps(), [100]);
    assert_eq!(
        service.take_requests().len(),
        3,
        "second post-action capture must not start after cancellation"
    );
}

#[test]
fn later_capture_failure_reports_unavailable_rather_than_earlier_capture_ids() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "role": "button", "name": "Apply", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements,
        )),
        Ok(ServiceResponse::Error {
            ok: false,
            code: "SKY_CUA_DEADLINE_EXCEEDED".into(),
            message: "capture deadline expired".into(),
            session_id: Some("mcp-conn-1".into()),
            turn_id: None,
            retry: Some("never".into()),
        }),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("later capture failed");

    assert_eq!(result["isError"], false);
    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], false);
    assert_eq!(update["reason"], "timed_out");
    assert_eq!(update["captures"], 2);
    assert_eq!(update["waited_ms"], 100);
    assert!(update.get("appshot_id").is_none());
    assert!(update.get("snapshot_id").is_none());
    assert!(!result.to_string().contains("shot-2"));
}

#[test]
fn follow_up_phase_shrinks_capture_deadlines_and_enforces_five_second_limit() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "role": "button", "name": "Apply", "state_flags": ["enabled"]}
    ]);
    let shot = |appshot_id, snapshot_id| {
        make_appshot(
            ShotSpec {
                appshot_id,
                snapshot_id,
                pid: 42,
                window_id: "100",
                title: "App",
                sha256: "same",
            },
            img.path(),
            elements.clone(),
        )
    };
    // Calls: observe(0), action(0), capture1(300ms), pause(100ms -> 400ms),
    // capture2(4600ms -> 5000ms total budget exhausted).
    let service = FakeMacService::macos([
        Ok(shot("shot-1", "snap-1")),
        Ok(ServiceResponse::ExecuteAction {
            outcome: completed_outcome("Activated"),
        }),
        Ok(shot("shot-2", "snap-2")),
        Ok(shot("shot-3", "snap-3")),
    ])
    .with_call_durations([0, 0, 300, 4_600]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "activate",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0
        }),
    )
    .expect("total time limit");

    let update = &result["structuredContent"]["result"]["observation_update"];
    assert_eq!(update["available"], true);
    assert_eq!(update["status"], "unchanged");
    assert_eq!(update["captures"], 2);
    assert_eq!(update["waited_ms"], 5_000);

    let requests = service.take_requests();
    assert_eq!(requests.len(), 4);
    assert!(matches!(
        &requests[2],
        ServiceRequest::MacAppShot { context, .. } if context.deadline_ms == Some(5_000)
    ));
    assert!(matches!(
        &requests[3],
        ServiceRequest::MacAppShot { context, .. } if context.deadline_ms == Some(4_600)
    ));
}

fn verified_mac_action(message: &str, revision: u64) -> ServiceResponse {
    ServiceResponse::MacAction {
        session_id: String::new(),
        turn_id: String::new(),
        snapshot_id: String::new(),
        outcome: Box::new(completed_outcome(message)),
        effect: Some(MacEffectReceipt {
            outcome: MacEffectOutcome::Verified,
            possible_write: true,
            revision,
            reads: 1,
            fallback_reads: 0,
        }),
    }
}

fn unknown_mac_action(message: &str) -> ServiceResponse {
    ServiceResponse::MacAction {
        session_id: String::new(),
        turn_id: String::new(),
        snapshot_id: String::new(),
        outcome: Box::new(ActionOutcome {
            success: false,
            message: message.into(),
            code: "SKY_CUA_ACTION_OUTCOME_UNKNOWN".into(),
            diagnostics: Vec::new(),
            agent_cursor: None,
        }),
        effect: Some(MacEffectReceipt {
            outcome: MacEffectOutcome::Unknown,
            possible_write: true,
            revision: 0,
            reads: 1,
            fallback_reads: 0,
        }),
    }
}

#[test]
fn press_steps_all_verified_attaches_one_final_observation_against_original_baseline() {
    let img = TempImage::new(b"png");
    let elements_initial = json!([
        {"element_index": 0, "parent_index": null, "role": "window", "name": "Step 0", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": 0, "role": "button", "name": "First", "state_flags": ["enabled"]},
        {"element_index": 2, "parent_index": 0, "role": "button", "name": "Second", "state_flags": ["enabled"]},
        {"element_index": 3, "parent_index": 0, "role": "static_text", "name": "Status", "value": "Init", "state_flags": ["enabled"]}
    ]);
    let elements_after_1 = json!([
        {"element_index": 0, "parent_index": null, "role": "window", "name": "Step 1", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": 0, "role": "button", "name": "First", "state_flags": ["enabled"]},
        {"element_index": 2, "parent_index": 0, "role": "button", "name": "Second", "state_flags": ["enabled"]},
        {"element_index": 3, "parent_index": 0, "role": "static_text", "name": "Status", "value": "Mid", "state_flags": ["enabled"]}
    ]);
    let elements_final = json!([
        {"element_index": 0, "parent_index": null, "role": "window", "name": "Step 2", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": 0, "role": "button", "name": "First", "state_flags": ["enabled"]},
        {"element_index": 2, "parent_index": 0, "role": "button", "name": "Second", "state_flags": ["enabled"]},
        {"element_index": 3, "parent_index": 0, "role": "static_text", "name": "Status", "value": "Done", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Step 0",
                sha256: "s0",
            },
            img.path(),
            elements_initial,
        )),
        Ok(verified_mac_action("Pressed First", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "Step 1",
                sha256: "s1",
            },
            img.path(),
            elements_after_1,
        )),
        Ok(verified_mac_action("Pressed Second", 3)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "Step 2",
                sha256: "s2",
            },
            img.path(),
            elements_final,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "Step 1"}},
                {"element_index": 2, "effect": {"kind": "value", "element_index": 3, "expected": "Done"}}
            ]
        }),
    )
    .expect("press steps");

    assert_eq!(result["isError"], false);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["all_verified"], true);
    assert_eq!(body["verified_count"], 2);
    assert_eq!(body["total_steps"], 2);
    assert_eq!(body["stop_reason"], "all_verified");
    assert_eq!(body["steps"][0]["status"], "verified");
    assert_eq!(body["steps"][1]["status"], "verified");

    // Final observation compares against original baseline ("Step 0", Status="Init").
    let update = &body["observation_update"];
    assert_eq!(update["available"], true);
    assert_eq!(update["appshot_id"], "shot-3");
    assert_eq!(update["snapshot_id"], "snap-3");
    assert_eq!(update["title"], "Step 2");
    assert_eq!(update["previous_title"], "Step 0");
    let status_change = update["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "Status")
        .expect("Status change");
    assert_eq!(status_change["previous_value"], "Init");
    assert_eq!(status_change["value"], "Done");

    let requests = service.take_requests();
    assert_eq!(requests.len(), 5);
    assert!(matches!(requests[0], ServiceRequest::MacAppShot { .. }));
    assert!(matches!(
        &requests[1],
        ServiceRequest::MacAction {
            snapshot_id,
            operation: sky_cua_platform::model::MacOperation::Press { element_index: 1 },
            ..
        } if snapshot_id == "snap-1"
    ));
    assert!(matches!(requests[2], ServiceRequest::MacAppShot { .. }));
    assert!(matches!(
        &requests[3],
        ServiceRequest::MacAction {
            snapshot_id,
            operation: sky_cua_platform::model::MacOperation::Press { element_index: 2 },
            effect: Some(sky_cua_platform::model::MacEffect::Value { element_index: 3, expected }),
            ..
        } if snapshot_id == "snap-2" && expected == "Done"
    ));
    assert!(matches!(requests[4], ServiceRequest::MacAppShot { .. }));
}

#[test]
fn press_steps_stops_on_unknown_second_press_and_never_sends_third() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "parent_index": null, "role": "button", "name": "One", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": null, "role": "button", "name": "Two", "state_flags": ["enabled"]},
        {"element_index": 2, "parent_index": null, "role": "button", "name": "Three", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(verified_mac_action("Pressed One", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "After One",
                sha256: "s1",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(unknown_mac_action("Effect readback timed out")),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "After One",
                sha256: "s2",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 0, "effect": {"kind": "window_title", "expected": "After One"}},
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "After Two"}},
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "After Three"}}
            ]
        }),
    )
    .expect("unknown second step");

    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Do not repeat the verified step(s)"));
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["all_verified"], false);
    assert_eq!(body["verified_count"], 1);
    assert_eq!(body["stop_reason"], "step_unknown");
    assert_eq!(body["steps"][0]["status"], "verified");
    assert_eq!(body["steps"][1]["status"], "unknown");
    assert_eq!(body["steps"][2]["status"], "not_started");
    assert_eq!(body["observation_update"]["appshot_id"], "shot-3");

    let requests = service.take_requests();
    assert_eq!(requests.len(), 5, "third press must never be sent");
    let presses: Vec<usize> = requests
        .iter()
        .filter_map(|req| match req {
            ServiceRequest::MacAction {
                operation: sky_cua_platform::model::MacOperation::Press { element_index },
                ..
            } => Some(*element_index),
            _ => None,
        })
        .collect();
    assert_eq!(presses, [0, 1]);
}

#[test]
fn press_steps_relocates_moved_control_and_effect_target_by_role_name_and_hierarchy() {
    let img = TempImage::new(b"png");
    let before_elements = json!([
        {"element_index": 0, "parent_index": null, "role": "window", "name": "Wizard 1", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": 0, "role": "group", "name": "Toolbar", "state_flags": ["enabled"]},
        {"element_index": 2, "parent_index": 1, "role": "button", "name": "Step A", "state_flags": ["enabled"]},
        {"element_index": 3, "parent_index": 1, "role": "button", "name": "Apply", "state_flags": ["enabled"]},
        {"element_index": 4, "parent_index": 0, "role": "group", "name": "Footer", "state_flags": ["enabled"]},
        {"element_index": 5, "parent_index": 4, "role": "button", "name": "Apply", "state_flags": ["enabled"]},
        {"element_index": 6, "parent_index": 4, "role": "check_box", "name": "Ready", "state_flags": ["enabled"]}
    ]);
    // After step 1, a banner inserts at index 1, shifting Toolbar Apply 3 -> 4 and Footer Ready 6 -> 7.
    let shifted_elements = json!([
        {"element_index": 0, "parent_index": null, "role": "window", "name": "Wizard 2", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": 0, "role": "static_text", "name": "Banner", "value": "Notice", "state_flags": ["enabled"]},
        {"element_index": 2, "parent_index": 0, "role": "group", "name": "Toolbar", "state_flags": ["enabled"]},
        {"element_index": 3, "parent_index": 2, "role": "button", "name": "Step A", "state_flags": ["enabled"]},
        {"element_index": 4, "parent_index": 2, "role": "button", "name": "Apply", "state_flags": ["enabled"]},
        {"element_index": 5, "parent_index": 0, "role": "group", "name": "Footer", "state_flags": ["enabled"]},
        {"element_index": 6, "parent_index": 5, "role": "button", "name": "Apply", "state_flags": ["enabled"]},
        {"element_index": 7, "parent_index": 5, "role": "check_box", "name": "Ready", "state_flags": ["enabled"]}
    ]);
    let final_elements = json!([
        {"element_index": 0, "parent_index": null, "role": "window", "name": "Wizard 2", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": 0, "role": "static_text", "name": "Banner", "value": "Notice", "state_flags": ["enabled"]},
        {"element_index": 2, "parent_index": 0, "role": "group", "name": "Toolbar", "state_flags": ["enabled"]},
        {"element_index": 3, "parent_index": 2, "role": "button", "name": "Step A", "state_flags": ["enabled"]},
        {"element_index": 4, "parent_index": 2, "role": "button", "name": "Apply", "state_flags": ["enabled"]},
        {"element_index": 5, "parent_index": 0, "role": "group", "name": "Footer", "state_flags": ["enabled"]},
        {"element_index": 6, "parent_index": 5, "role": "button", "name": "Apply", "state_flags": ["enabled"]},
        {"element_index": 7, "parent_index": 5, "role": "check_box", "name": "Ready", "state_flags": ["enabled", "selected"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Wizard 1",
                sha256: "s0",
            },
            img.path(),
            before_elements,
        )),
        Ok(verified_mac_action("Pressed Step A", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "Wizard 2",
                sha256: "s1",
            },
            img.path(),
            shifted_elements,
        )),
        Ok(verified_mac_action("Pressed Toolbar Apply", 3)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "Wizard 2",
                sha256: "s2",
            },
            img.path(),
            final_elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "Wizard 2"}},
                {"element_index": 3, "effect": {"kind": "selected", "element_index": 6, "expected": true}}
            ]
        }),
    )
    .expect("relocated control");

    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"]["result"]["verified_count"], 2);

    let requests = service.take_requests();
    assert_eq!(requests.len(), 5);
    assert!(matches!(
        &requests[3],
        ServiceRequest::MacAction {
            snapshot_id,
            operation: sky_cua_platform::model::MacOperation::Press { element_index: 4 },
            effect: Some(sky_cua_platform::model::MacEffect::Selected { element_index: 7, expected: true }),
            ..
        } if snapshot_id == "snap-2"
    ));
}

#[test]
fn press_steps_duplicate_missing_unnamed_or_disabled_stops_before_input() {
    let img = TempImage::new(b"png");
    let (registry, model, heuristics) = mac_registry(true);

    // 1) Duplicate control in original observation stops before step 1 (zero presses sent).
    let dup_service = FakeMacService::macos([Ok(make_appshot(
        ShotSpec {
            appshot_id: "shot-1",
            snapshot_id: "snap-1",
            pid: 42,
            window_id: "100",
            title: "App",
            sha256: "s0",
        },
        img.path(),
        json!([
            {"element_index": 0, "parent_index": null, "role": "button", "name": "Start", "state_flags": ["enabled"]},
            {"element_index": 1, "parent_index": null, "role": "button", "name": "Next", "state_flags": ["enabled"]},
            {"element_index": 2, "parent_index": null, "role": "button", "name": "Next", "state_flags": ["enabled"]}
        ]),
    ))]);
    observe_window(&dup_service, &registry, &model, &heuristics, 42, "100");
    let dup = handle_session_tool_call(
        &dup_service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
            ]
        }),
    )
    .expect("duplicate");
    assert_eq!(dup["isError"], true);
    assert_eq!(
        dup["structuredContent"]["result"]["stop_reason"],
        "control_ambiguous"
    );
    assert_eq!(dup["structuredContent"]["result"]["verified_count"], 0);
    assert_eq!(
        dup_service.take_requests().len(),
        1,
        "only initial observe; zero presses sent"
    );

    // 2) Unnamed control for step 2 stops before step 1 (zero presses sent).
    let unnamed_service = FakeMacService::macos([Ok(make_appshot(
        ShotSpec {
            appshot_id: "shot-1",
            snapshot_id: "snap-1",
            pid: 42,
            window_id: "100",
            title: "App",
            sha256: "s0",
        },
        img.path(),
        json!([
            {"element_index": 0, "parent_index": null, "role": "button", "name": "Start", "state_flags": ["enabled"]},
            {"element_index": 1, "parent_index": null, "role": "button", "state_flags": ["enabled"]}
        ]),
    ))]);
    observe_window(&unnamed_service, &registry, &model, &heuristics, 42, "100");
    let unnamed = handle_session_tool_call(
        &unnamed_service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
            ]
        }),
    )
    .expect("unnamed");
    assert_eq!(unnamed["isError"], true);
    assert_eq!(
        unnamed["structuredContent"]["result"]["stop_reason"],
        "control_unnamed"
    );
    assert_eq!(unnamed_service.take_requests().len(), 1);

    // 3) Missing or disabled control in fresh capture after step 1 stops before step 2.
    for (label, after_elements, expected_reason) in [
        (
            "missing",
            json!([
                {"element_index": 0, "parent_index": null, "role": "button", "name": "Start", "state_flags": ["enabled"]}
            ]),
            "control_not_found",
        ),
        (
            "disabled",
            json!([
                {"element_index": 0, "parent_index": null, "role": "button", "name": "Start", "state_flags": ["enabled"]},
                {"element_index": 1, "parent_index": null, "role": "button", "name": "Next", "state_flags": ["disabled"]}
            ]),
            "control_disabled",
        ),
    ] {
        let svc = FakeMacService::macos([
            Ok(make_appshot(
                ShotSpec {
                    appshot_id: "shot-1",
                    snapshot_id: "snap-1",
                    pid: 42,
                    window_id: "100",
                    title: "App",
                    sha256: "s0",
                },
                img.path(),
                json!([
                    {"element_index": 0, "parent_index": null, "role": "button", "name": "Start", "state_flags": ["enabled"]},
                    {"element_index": 1, "parent_index": null, "role": "button", "name": "Next", "state_flags": ["enabled"]}
                ]),
            )),
            Ok(verified_mac_action("Pressed Start", 2)),
            Ok(make_appshot(
                ShotSpec {
                    appshot_id: "shot-2",
                    snapshot_id: "snap-2",
                    pid: 42,
                    window_id: "100",
                    title: "A",
                    sha256: "s1",
                },
                img.path(),
                after_elements,
            )),
        ]);
        observe_window(&svc, &registry, &model, &heuristics, 42, "100");
        let res = handle_session_tool_call(
            &svc,
            &heuristics,
            &model,
            &registry,
            "desktop_action",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "reversible": true,
                "steps": [
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                    {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
                ]
            }),
        )
        .expect(label);
        assert_eq!(res["isError"], true, "{label}");
        let body = &res["structuredContent"]["result"];
        assert_eq!(body["verified_count"], 1, "{label}");
        assert_eq!(body["stop_reason"], expected_reason, "{label}");
        assert_eq!(body["steps"][0]["status"], "verified", "{label}");
        assert_eq!(body["steps"][1]["status"], "refused", "{label}");
        assert_eq!(
            body["observation_update"]["appshot_id"], "shot-2",
            "{label}"
        );
        assert_eq!(
            svc.take_requests().len(),
            3,
            "{label}: observe + step 1 + between-step capture only"
        );
    }
}

#[test]
fn press_steps_refuse_to_match_controls_in_an_incomplete_tree() {
    let img = TempImage::new(b"png");
    let (registry, model, heuristics) = mac_registry(true);
    let shot = |appshot_id: &str, snapshot_id: &str, title: &str, complete: bool| {
        let mut response = make_appshot(
            ShotSpec {
                appshot_id,
                snapshot_id,
                pid: 42,
                window_id: "100",
                title,
                sha256: appshot_id,
            },
            img.path(),
            json!([
                {"element_index": 0, "parent_index": null, "role": "button", "name": "Start", "state_flags": ["enabled"]},
                {"element_index": 1, "parent_index": null, "role": "button", "name": "Next", "state_flags": ["enabled"]}
            ]),
        );
        if let ServiceResponse::AppShotCapture { result } = &mut response {
            result.appshot.as_mut().unwrap().coverage.semantics_complete = complete;
        }
        response
    };

    // The original list is partial: no press. The fresh list is partial: stop after step 1.
    for (original_complete, verified, requests) in [(false, 0, 1), (true, 1, 3)] {
        let service = FakeMacService::macos([
            Ok(shot("shot-1", "snap-1", "App", original_complete)),
            Ok(verified_mac_action("Pressed Start", 2)),
            Ok(shot("shot-2", "snap-2", "A", false)),
        ]);
        observe_window(&service, &registry, &model, &heuristics, 42, "100");
        let reply = handle_session_tool_call(
            &service,
            &heuristics,
            &model,
            &registry,
            "desktop_action",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "reversible": true,
                "steps": [
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                    {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
                ]
            }),
        )
        .expect("steps");
        assert_eq!(reply["isError"], true);
        let body = &reply["structuredContent"]["result"];
        assert_eq!(body["stop_reason"], "tree_incomplete");
        assert_eq!(body["verified_count"], verified);
        assert_eq!(service.take_requests().len(), requests);
    }
}

#[test]
fn press_steps_refuses_missing_reversible_mixed_forms_bad_counts_and_background_only() {
    let service = FakeMacService::macos([]);
    let (registry, model, heuristics) = mac_registry(true);

    for (label, args) in [
        (
            "missing_reversible",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "steps": [
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                    {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
                ]
            }),
        ),
        (
            "reversible_false",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "reversible": false,
                "steps": [
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                    {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
                ]
            }),
        ),
        (
            "background_only",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "background_only": true,
                "steps": [
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}}
                ]
            }),
        ),
        (
            "mixed_forms",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "element_index": 0,
                "effect": {"kind": "window_title", "expected": "A"},
                "steps": [
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}}
                ]
            }),
        ),
        (
            "empty_steps",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "steps": []
            }),
        ),
        (
            "too_many_steps",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "reversible": true,
                "steps": [
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "1"}},
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "2"}},
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "3"}},
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "4"}},
                    {"element_index": 0, "effect": {"kind": "window_title", "expected": "5"}}
                ]
            }),
        ),
    ] {
        let res = handle_session_tool_call(
            &service,
            &heuristics,
            &model,
            &registry,
            "desktop_action",
            args,
        )
        .expect(label);
        assert_eq!(res["isError"], true, "{label} must fail");
    }
    assert!(
        service.take_requests().is_empty(),
        "invalid press step calls must send zero service requests"
    );
}

#[test]
fn press_steps_stops_on_cancellation_between_steps() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "parent_index": null, "role": "button", "name": "One", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": null, "role": "button", "name": "Two", "state_flags": ["enabled"]}
    ]);
    // Request 0 is observe; request 1 is step 1 MacAction -> cancel immediately after request 1.
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements,
        )),
        Ok(verified_mac_action("Pressed One", 2)),
    ])
    .cancel_after_request(1);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
            ]
        }),
    )
    .expect("cancelled between steps");

    assert_eq!(result["isError"], true);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["verified_count"], 1);
    assert_eq!(body["stop_reason"], "cancelled");
    assert_eq!(body["steps"][0]["status"], "verified");
    assert_eq!(body["steps"][1]["status"], "not_started");
    assert!(body.get("observation_update").is_none());
    assert_eq!(service.take_requests().len(), 2);
}

#[test]
fn press_steps_stops_when_window_is_replaced_between_steps() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "parent_index": null, "role": "button", "name": "One", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": null, "role": "button", "name": "Two", "state_flags": ["enabled"]}
    ]);
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(verified_mac_action("Pressed One", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "200",
                title: "Other",
                sha256: "s1",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
            ]
        }),
    )
    .expect("window replaced");

    assert_eq!(result["isError"], true);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["verified_count"], 1);
    assert_eq!(body["stop_reason"], "different_window");
    assert_eq!(body["steps"][0]["status"], "verified");
    assert_eq!(body["steps"][1]["status"], "not_started");
    assert_eq!(body["observation_update"]["available"], false);
    assert_eq!(body["observation_update"]["reason"], "different_window");
    assert_eq!(
        service.take_requests().len(),
        3,
        "step 2 must not run after window replacement"
    );
}

#[test]
fn press_steps_stops_before_starting_a_press_without_enough_time_remaining() {
    let img = TempImage::new(b"png");
    let elements = json!([
        {"element_index": 0, "parent_index": null, "role": "button", "name": "One", "state_flags": ["enabled"]},
        {"element_index": 1, "parent_index": null, "role": "button", "name": "Two", "state_flags": ["enabled"]}
    ]);
    // observe(0ms), step 1 MacAction(8600ms -> only 1400ms left < 1500ms press deadline), final observe(0ms).
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(verified_mac_action("Pressed One", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "A",
                sha256: "s1",
            },
            img.path(),
            elements,
        )),
    ])
    .with_call_durations([0, 8_600, 0]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 0, "effect": {"kind": "window_title", "expected": "A"}},
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "B"}}
            ]
        }),
    )
    .expect("time limit");

    assert_eq!(result["isError"], true);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["verified_count"], 1);
    assert_eq!(body["stop_reason"], "time_limit");
    assert_eq!(body["steps"][0]["status"], "verified");
    assert_eq!(body["steps"][1]["status"], "not_started");
    assert_eq!(body["observation_update"]["appshot_id"], "shot-2");

    let requests = service.take_requests();
    assert_eq!(requests.len(), 3);
    assert!(matches!(requests[1], ServiceRequest::MacAction { .. }));
    assert!(matches!(requests[2], ServiceRequest::MacAppShot { .. }));
}

#[test]
fn press_steps_refuses_hidden_text_controls_and_never_leaks_secret_values() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([Ok(make_appshot(
        ShotSpec {
            appshot_id: "shot-1",
            snapshot_id: "snap-1",
            pid: 42,
            window_id: "100",
            title: "Login",
            sha256: "s0",
        },
        img.path(),
        json!([
            {"element_index": 0, "parent_index": null, "role": "button", "name": "Reveal", "state_flags": ["enabled"]},
            {
                "element_index": 1,
                "parent_index": null,
                "role": "text_field",
                "name": "Passcode",
                "value": "top-secret-passcode",
                "state_flags": ["enabled", "password"],
                "text": {"character_count": 19, "content": "top-secret-passcode", "content_suppressed": true}
            }
        ]),
    ))]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 0, "effect": {"kind": "window_title", "expected": "Next"}},
                {"element_index": 0, "effect": {"kind": "value", "element_index": 1, "expected": "shown"}}
            ]
        }),
    )
    .expect("hidden text refusal");

    assert_eq!(result["isError"], true);
    assert_eq!(
        result["structuredContent"]["result"]["stop_reason"],
        "control_hidden_text"
    );
    assert!(!result.to_string().contains("top-secret-passcode"));
    assert_eq!(service.take_requests().len(), 1);
}

#[test]
fn single_press_reply_shape_stays_unchanged_alongside_steps_support() {
    let img = TempImage::new(b"png");
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Step 0",
                sha256: "s0",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Go", "state_flags": ["enabled"]}]),
        )),
        Ok(verified_mac_action("Pressed Go", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "Step 1",
                sha256: "s1",
            },
            img.path(),
            json!([{"element_index": 0, "role": "button", "name": "Go", "state_flags": ["enabled"]}]),
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "element_index": 0,
            "effect": {"kind": "window_title", "expected": "Step 1"}
        }),
    )
    .expect("single press");

    assert_eq!(result["isError"], false);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["outcome"]["code"], "Completed");
    assert_eq!(body["effect"]["outcome"], "verified");
    assert_eq!(body["observation_update"]["appshot_id"], "shot-2");
    assert!(body.get("steps").is_none());
    assert!(body.get("all_verified").is_none());
    assert!(body.get("route").is_none());
}

fn sequence_eligible_elements() -> Value {
    json!([
        {
            "element_index": 0,
            "parent_index": null,
            "role": "window",
            "name": "Start",
            "state_flags": ["ax", "enabled"],
            "semantic_actions": [],
            "bounds": {"x": 0.0, "y": 0.0, "width": 300.0, "height": 200.0, "space": "stream_pixels"},
            "backend_ref": "ax-0"
        },
        {
            "element_index": 1,
            "parent_index": 0,
            "role": "button",
            "name": "North",
            "state_flags": ["ax", "enabled"],
            "semantic_actions": ["click"],
            "bounds": {"x": 10.0, "y": 10.0, "width": 80.0, "height": 30.0, "space": "stream_pixels"},
            "backend_ref": "ax-1"
        },
        {
            "element_index": 2,
            "parent_index": 0,
            "role": "button",
            "name": "South",
            "state_flags": ["ax", "enabled"],
            "semantic_actions": ["click"],
            "bounds": {"x": 100.0, "y": 10.0, "width": 80.0, "height": 30.0, "space": "stream_pixels"},
            "backend_ref": "ax-2"
        }
    ])
}

fn verified_evidence(id: u16, revision: u64) -> MacSequenceEvidence {
    MacSequenceEvidence {
        id,
        elapsed_us: 15_000,
        effect: MacEffectReceipt {
            outcome: MacEffectOutcome::Verified,
            possible_write: true,
            revision,
            reads: 1,
            fallback_reads: 0,
        },
    }
}

#[test]
fn sequence_route_chosen_only_when_eligible_and_builds_reversible_presses() {
    let img = TempImage::new(b"png");
    let elements = sequence_eligible_elements();
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::MacSequence {
            session_id: String::new(),
            turn_id: String::new(),
            snapshot_id: String::new(),
            receipt: MacSequenceReceipt {
                stop: MacSequenceStop::Complete,
                verified: vec![verified_evidence(1, 2), verified_evidence(2, 3)],
                last_possible_write: Some(2),
                skipped: Vec::new(),
                revision: Some(3),
            },
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "South",
                sha256: "s1",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "North"}},
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "South"}}
            ]
        }),
    )
    .expect("eligible sequence");

    assert_eq!(result["isError"], false);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["route"], "sequence");
    assert_eq!(body["all_verified"], true);
    assert_eq!(body["verified_count"], 2);
    assert_eq!(body["stop_reason"], "all_verified");
    assert_eq!(body["steps"][0]["status"], "verified");
    assert_eq!(body["steps"][1]["status"], "verified");
    assert_eq!(body["observation_update"]["appshot_id"], "shot-2");
    assert_eq!(body["observation_update"]["previous_title"], "Start");
    assert_eq!(body["observation_update"]["title"], "South");

    let requests = service.take_requests();
    assert_eq!(requests.len(), 3);
    assert!(matches!(
        &requests[1],
        ServiceRequest::MacSequence { context, plan }
            if context.session_id == "mcp-conn-1"
                && context.appshot_id.as_deref() == Some("shot-1")
                && context.deadline_ms == Some(4_500)
                && plan.snapshot_id == "snap-1"
                && !plan.background_only
                && plan.deadline_unix_ms == 1_800_000_004_500
                && plan.reversible_presses == ["North", "South"]
                && plan.steps.len() == 2
                && plan.steps[0].id == 1
                && plan.steps[0].element_index == 1
                && plan.steps[1].id == 2
                && plan.steps[1].element_index == 2
    ));
    assert!(matches!(requests[2], ServiceRequest::MacAppShot { .. }));

    // Repeated consecutive titles are ineligible for MacSequence and choose checked_presses.
    let ineligible_service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            sequence_eligible_elements(),
        )),
        Ok(verified_mac_action("Pressed North", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "North",
                sha256: "s1",
            },
            img.path(),
            sequence_eligible_elements(),
        )),
        Ok(verified_mac_action("Pressed South", 3)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "North",
                sha256: "s2",
            },
            img.path(),
            sequence_eligible_elements(),
        )),
    ]);
    observe_window(
        &ineligible_service,
        &registry,
        &model,
        &heuristics,
        42,
        "100",
    );
    let repeated = handle_session_tool_call(
        &ineligible_service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "North"}},
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "North"}}
            ]
        }),
    )
    .expect("repeated title uses checked presses");
    assert_eq!(repeated["isError"], false);
    assert_eq!(
        repeated["structuredContent"]["result"]["route"],
        "checked_presses"
    );
    let inelig_reqs = ineligible_service.take_requests();
    assert_eq!(inelig_reqs.len(), 5);
    assert!(
        !inelig_reqs
            .iter()
            .any(|req| matches!(req, ServiceRequest::MacSequence { .. }))
    );
}

#[test]
fn editable_text_control_disqualifies_sequence_and_chooses_checked_presses() {
    let img = TempImage::new(b"png");
    let mut elements = sequence_eligible_elements();
    elements.as_array_mut().unwrap().push(json!({
        "element_index": 3,
        "parent_index": 0,
        "role": "text_field",
        "name": "Notes",
        "supports_editable_text": true,
        "state_flags": ["ax", "enabled"],
        "semantic_actions": [],
        "bounds": {"x": 10.0, "y": 50.0, "width": 200.0, "height": 30.0, "space": "stream_pixels"},
        "backend_ref": "ax-3"
    }));
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(verified_mac_action("Pressed North", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "North",
                sha256: "s1",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(verified_mac_action("Pressed South", 3)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "South",
                sha256: "s2",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "North"}},
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "South"}}
            ]
        }),
    )
    .expect("editable text uses checked presses");

    assert_eq!(result["isError"], false);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["route"], "checked_presses");
    assert_eq!(body["verified_count"], 2);

    let requests = service.take_requests();
    assert_eq!(requests.len(), 5);
    assert!(
        !requests
            .iter()
            .any(|req| matches!(req, ServiceRequest::MacSequence { .. })),
        "editable text must disqualify MacSequence"
    );
    assert!(matches!(requests[1], ServiceRequest::MacAction { .. }));
    assert!(matches!(requests[3], ServiceRequest::MacAction { .. }));
}

#[test]
fn refused_sequence_stops_and_never_falls_back_to_separate_presses() {
    let img = TempImage::new(b"png");
    let elements = sequence_eligible_elements();
    let (registry, model, heuristics) = mac_registry(true);

    // Case 1: Refused before step 1 (0 verified) -> still never falls back to MacAction.
    let service_zero = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::MacSequence {
            session_id: String::new(),
            turn_id: String::new(),
            snapshot_id: String::new(),
            receipt: MacSequenceReceipt {
                stop: MacSequenceStop::Refused,
                verified: Vec::new(),
                last_possible_write: None,
                skipped: vec![1, 2],
                revision: None,
            },
        }),
    ]);
    observe_window(&service_zero, &registry, &model, &heuristics, 42, "100");
    let res_zero = handle_session_tool_call(
        &service_zero,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "North"}},
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "South"}}
            ]
        }),
    )
    .expect("refused sequence at step 1");
    assert_eq!(res_zero["isError"], true);
    let body0 = &res_zero["structuredContent"]["result"];
    assert_eq!(body0["route"], "sequence");
    assert_eq!(body0["verified_count"], 0);
    assert_eq!(body0["stop_reason"], "sequence_refused");
    assert_eq!(body0["steps"][0]["status"], "refused");
    assert_eq!(body0["steps"][1]["status"], "not_started");
    let reqs0 = service_zero.take_requests();
    assert_eq!(reqs0.len(), 2, "observe + MacSequence only; no MacAction");
    assert!(matches!(reqs0[1], ServiceRequest::MacSequence { .. }));

    // Case 2: Refused before step 2 (1 verified) -> reports step 1 verified, no MacAction.
    let service_partial = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::MacSequence {
            session_id: String::new(),
            turn_id: String::new(),
            snapshot_id: String::new(),
            receipt: MacSequenceReceipt {
                stop: MacSequenceStop::Refused,
                verified: vec![verified_evidence(1, 2)],
                last_possible_write: Some(1),
                skipped: vec![2],
                revision: Some(2),
            },
        }),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "North",
                sha256: "s1",
            },
            img.path(),
            elements,
        )),
    ]);
    observe_window(&service_partial, &registry, &model, &heuristics, 42, "100");
    let res_partial = handle_session_tool_call(
        &service_partial,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "North"}},
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "South"}}
            ]
        }),
    )
    .expect("refused sequence at step 2");
    assert_eq!(res_partial["isError"], true);
    let body1 = &res_partial["structuredContent"]["result"];
    assert_eq!(body1["route"], "sequence");
    assert_eq!(body1["verified_count"], 1);
    assert_eq!(body1["steps"][0]["status"], "verified");
    assert_eq!(body1["steps"][1]["status"], "refused");
    assert_eq!(body1["observation_update"]["appshot_id"], "shot-2");
    let reqs1 = service_partial.take_requests();
    assert_eq!(reqs1.len(), 3);
    assert!(matches!(reqs1[1], ServiceRequest::MacSequence { .. }));
    assert!(matches!(reqs1[2], ServiceRequest::MacAppShot { .. }));
}

#[test]
fn inconsistent_sequence_receipt_is_treated_as_unknown_outcome() {
    let img = TempImage::new(b"png");
    let elements = sequence_eligible_elements();
    let (registry, model, heuristics) = mac_registry(true);

    let bad_replies = [
        (
            "wrong_turn",
            ServiceResponse::MacSequence {
                session_id: String::new(),
                turn_id: "wrong-turn".into(),
                snapshot_id: String::new(),
                receipt: MacSequenceReceipt {
                    stop: MacSequenceStop::Complete,
                    verified: vec![verified_evidence(1, 2), verified_evidence(2, 3)],
                    last_possible_write: Some(2),
                    skipped: Vec::new(),
                    revision: Some(3),
                },
            },
        ),
        (
            "wrong_order",
            ServiceResponse::MacSequence {
                session_id: String::new(),
                turn_id: String::new(),
                snapshot_id: String::new(),
                receipt: MacSequenceReceipt {
                    stop: MacSequenceStop::Complete,
                    verified: vec![verified_evidence(2, 2), verified_evidence(1, 3)],
                    last_possible_write: Some(2),
                    skipped: Vec::new(),
                    revision: Some(3),
                },
            },
        ),
        (
            "inconsistent_skipped",
            ServiceResponse::MacSequence {
                session_id: String::new(),
                turn_id: String::new(),
                snapshot_id: String::new(),
                receipt: MacSequenceReceipt {
                    stop: MacSequenceStop::Unknown,
                    verified: vec![verified_evidence(1, 2)],
                    last_possible_write: Some(2),
                    skipped: vec![2],
                    revision: Some(2),
                },
            },
        ),
    ];

    for (label, bad_reply) in bad_replies {
        let service = FakeMacService::macos([
            Ok(make_appshot(
                ShotSpec {
                    appshot_id: "shot-1",
                    snapshot_id: "snap-1",
                    pid: 42,
                    window_id: "100",
                    title: "Start",
                    sha256: "s0",
                },
                img.path(),
                elements.clone(),
            )),
            Ok(bad_reply),
            Ok(make_appshot(
                ShotSpec {
                    appshot_id: "shot-2",
                    snapshot_id: "snap-2",
                    pid: 42,
                    window_id: "100",
                    title: "North",
                    sha256: "s1",
                },
                img.path(),
                elements.clone(),
            )),
        ]);
        observe_window(&service, &registry, &model, &heuristics, 42, "100");
        let res = handle_session_tool_call(
            &service,
            &heuristics,
            &model,
            &registry,
            "desktop_action",
            json!({
                "operation": "press",
                "pid": 42,
                "window_id": "100",
                "appshot_id": "shot-1",
                "snapshot_id": "snap-1",
                "reversible": true,
                "steps": [
                    {"element_index": 1, "effect": {"kind": "window_title", "expected": "North"}},
                    {"element_index": 2, "effect": {"kind": "window_title", "expected": "South"}}
                ]
            }),
        )
        .expect(label);

        assert_eq!(res["isError"], true, "{label}");
        let body = &res["structuredContent"]["result"];
        assert_eq!(body["route"], "sequence", "{label}");
        assert_eq!(body["stop_reason"], "inconsistent_receipt", "{label}");
        assert_eq!(body["verified_count"], 0, "{label}");
        assert_eq!(body["steps"][0]["status"], "unknown", "{label}");
        assert_eq!(body["steps"][1]["status"], "unknown", "{label}");
        assert_eq!(
            body["observation_update"]["appshot_id"], "shot-2",
            "{label}"
        );
        let reqs = service.take_requests();
        assert_eq!(reqs.len(), 3, "{label}: no separate presses");
        assert!(matches!(reqs[1], ServiceRequest::MacSequence { .. }));
    }
}

#[test]
fn absent_sequence_capability_uses_checked_presses_route() {
    let img = TempImage::new(b"png");
    let elements = sequence_eligible_elements();
    let service = FakeMacService::macos([
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-1",
                snapshot_id: "snap-1",
                pid: 42,
                window_id: "100",
                title: "Start",
                sha256: "s0",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(ServiceResponse::Error {
            ok: false,
            code: "SKY_CUA_CAPABILITY_MISSING".into(),
            message: "Service must support mac.sequence.v1, mac.effect.v1, mac.press, turn.cancel"
                .into(),
            session_id: None,
            turn_id: None,
            retry: Some("never".into()),
        }),
        Ok(verified_mac_action("Pressed North", 2)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-2",
                snapshot_id: "snap-2",
                pid: 42,
                window_id: "100",
                title: "North",
                sha256: "s1",
            },
            img.path(),
            elements.clone(),
        )),
        Ok(verified_mac_action("Pressed South", 3)),
        Ok(make_appshot(
            ShotSpec {
                appshot_id: "shot-3",
                snapshot_id: "snap-3",
                pid: 42,
                window_id: "100",
                title: "South",
                sha256: "s2",
            },
            img.path(),
            elements,
        )),
    ]);
    let (registry, model, heuristics) = mac_registry(true);

    observe_window(&service, &registry, &model, &heuristics, 42, "100");
    let result = handle_session_tool_call(
        &service,
        &heuristics,
        &model,
        &registry,
        "desktop_action",
        json!({
            "operation": "press",
            "pid": 42,
            "window_id": "100",
            "appshot_id": "shot-1",
            "snapshot_id": "snap-1",
            "reversible": true,
            "steps": [
                {"element_index": 1, "effect": {"kind": "window_title", "expected": "North"}},
                {"element_index": 2, "effect": {"kind": "window_title", "expected": "South"}}
            ]
        }),
    )
    .expect("absent sequence capability");

    assert_eq!(result["isError"], false);
    let body = &result["structuredContent"]["result"];
    assert_eq!(body["route"], "checked_presses");
    assert_eq!(body["all_verified"], true);
    assert_eq!(body["verified_count"], 2);
    assert_eq!(body["observation_update"]["appshot_id"], "shot-3");

    let requests = service.take_requests();
    assert_eq!(requests.len(), 6);
    assert!(matches!(requests[1], ServiceRequest::MacSequence { .. }));
    assert!(matches!(requests[2], ServiceRequest::MacAction { .. }));
    assert!(matches!(requests[3], ServiceRequest::MacAppShot { .. }));
    assert!(matches!(requests[4], ServiceRequest::MacAction { .. }));
    assert!(matches!(requests[5], ServiceRequest::MacAppShot { .. }));
}
