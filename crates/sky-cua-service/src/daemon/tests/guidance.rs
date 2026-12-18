//! Public `mac_guidance` routing, ownership, and side-effect tests (#180).
use super::*;
use sky_cua_platform::model::{
    GuidanceAnchor, GuidanceAuthority, GuidanceMarkGeometry, GuidanceMarkInput,
    GuidanceMarkKindTag, GuidanceRect, GuidanceTargetRef, MAC_GUIDANCE_V1, MacGuidanceAction,
    MacGuidanceOp, MacGuidanceResult, PendingDecisionOutcome, Point2,
};

/// A macOS backend that counts every call that could move input, focus, or
/// session presence. Guidance must leave all of them at zero.
#[derive(Debug, Clone, Default)]
struct GuidanceBackend {
    mac: bool,
    actions: Arc<AtomicUsize>,
    presence: Arc<AtomicUsize>,
    window_reads: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl DesktopBackend for GuidanceBackend {
    fn supports_mac_cua(&self) -> bool {
        self.mac
    }

    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        Ok(snapshot(None, Vec::new()).environment)
    }

    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        Ok(Vec::new())
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>, BackendError> {
        self.window_reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![fake_window()])
    }

    async fn get_app_state(
        &self,
        _selector: Option<AppSelector>,
        _capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        Ok(snapshot(None, Vec::new()))
    }

    async fn screenshot(
        &self,
        _target: Option<WindowTarget>,
        _display_target: Option<DisplayTarget>,
    ) -> Result<AppStateSnapshot, BackendError> {
        Ok(snapshot(None, Vec::new()))
    }

    async fn execute_action(&self, _request: ActionRequest) -> Result<ActionOutcome, BackendError> {
        self.actions.fetch_add(1, Ordering::SeqCst);
        Ok(success_outcome())
    }

    async fn ensure_session_presence(
        &self,
        intent: SessionPresenceIntent,
    ) -> Result<SessionPresenceStatus, BackendError> {
        self.presence.fetch_add(1, Ordering::SeqCst);
        Ok(SessionPresenceStatus {
            backend: "guidance-test".into(),
            supported: true,
            unlock_supported: true,
            locked: Some(false),
            lock_inhibited: intent.inhibit_lock,
            suspend_inhibited: intent.inhibit_suspend,
            detail: String::new(),
        })
    }
}

fn mac_backend() -> GuidanceBackend {
    GuidanceBackend {
        mac: true,
        ..GuidanceBackend::default()
    }
}

fn guidance_daemon(backend: GuidanceBackend, overlay: OverlayController) -> ServiceDaemon {
    // Presence enabled, so any request that wanted a hold would reach the backend.
    daemon_with_phone_and_overlay(
        Box::new(backend),
        SessionPresenceConfig {
            enabled: true,
            idle_release: Duration::from_secs(90),
            unlock: true,
            relock: false,
            inhibit_lock: true,
            inhibit_suspend: true,
        },
        test_phone_manager(),
        overlay,
    )
}

fn context() -> CuaRequestContext {
    CuaRequestContext {
        session_id: "guide-test".into(),
        turn_id: "t1".into(),
        appshot_id: None,
        deadline_ms: None,
    }
}

async fn guidance(daemon: &ServiceDaemon, action: MacGuidanceAction) -> ServiceResponse {
    daemon
        .handle(ServiceRequest::MacGuidance {
            context: context(),
            action: Box::new(action),
        })
        .await
}

async fn ok(daemon: &ServiceDaemon, action: MacGuidanceAction) -> MacGuidanceResult {
    match guidance(daemon, action).await {
        ServiceResponse::MacGuidance { result, .. } => *result,
        other => panic!("expected mac_guidance, got {other:?}"),
    }
}

async fn error_code(daemon: &ServiceDaemon, action: MacGuidanceAction) -> String {
    match guidance(daemon, action).await {
        ServiceResponse::Error { code, .. } => code,
        other => panic!("expected an error, got {other:?}"),
    }
}

async fn open(daemon: &ServiceDaemon) -> (String, String) {
    let result = ok(daemon, MacGuidanceAction::Open { idle_ttl_ms: None }).await;
    assert_eq!(result.op, MacGuidanceOp::Open);
    assert!(result.accepted, "{:?}", result.diagnostics);
    (
        result.session_id.expect("session id"),
        result.caller_token.expect("caller token"),
    )
}

fn point(id: &str) -> Box<GuidanceMarkInput> {
    Box::new(GuidanceMarkInput {
        id: id.into(),
        target: GuidanceTargetRef::default(),
        screen_id: None,
        anchor: GuidanceAnchor::DesktopLogical,
        geometry: GuidanceMarkGeometry::Point {
            position: Point2 { x: 40.0, y: 30.0 },
            radius_px: None,
        },
        tone: None,
        ttl_ms: Some(10_000),
        reduced_motion: Some(true),
        require_capture_exclusion: Some(false),
    })
}

fn upsert(session: &(String, String), id: &str) -> MacGuidanceAction {
    MacGuidanceAction::Upsert {
        session_id: session.0.clone(),
        caller_token: session.1.clone(),
        mark: point(id),
        generation: None,
        wait_ms: None,
    }
}

fn status(session: &(String, String)) -> MacGuidanceAction {
    MacGuidanceAction::Status {
        session_id: Some(session.0.clone()),
        caller_token: Some(session.1.clone()),
    }
}

#[tokio::test]
async fn health_advertises_guidance_only_on_mac_with_an_overlay_host() {
    let capabilities = |daemon: ServiceDaemon| async move {
        match daemon.handle(ServiceRequest::Health).await {
            ServiceResponse::Health { capabilities, .. } => capabilities,
            other => panic!("unexpected health response: {other:?}"),
        }
    };
    let mac = capabilities(guidance_daemon(
        mac_backend(),
        OverlayController::new_for_tests_in_process(),
    ))
    .await;
    assert!(mac.iter().any(|cap| cap == MAC_GUIDANCE_V1));

    let non_mac = capabilities(guidance_daemon(
        GuidanceBackend::default(),
        OverlayController::new_for_tests_in_process(),
    ))
    .await;
    assert!(!non_mac.iter().any(|cap| cap == MAC_GUIDANCE_V1));

    // No overlay host (SKY_CUA_OVERLAY_BACKEND=none): never advertise.
    let disabled = capabilities(guidance_daemon(
        mac_backend(),
        OverlayController::new_for_tests(),
    ))
    .await;
    assert!(!disabled.iter().any(|cap| cap == MAC_GUIDANCE_V1));
}

#[tokio::test]
async fn non_mac_service_refuses_guidance() {
    let daemon = guidance_daemon(
        GuidanceBackend::default(),
        OverlayController::new_for_tests_in_process(),
    );
    assert_eq!(
        error_code(&daemon, MacGuidanceAction::Open { idle_ttl_ms: None }).await,
        "SKY_CUA_TARGET_UNAVAILABLE"
    );
}

#[tokio::test]
async fn guide_only_marks_round_trip_without_any_input_focus_or_presence_side_effect() {
    let backend = mac_backend();
    let daemon = guidance_daemon(
        backend.clone(),
        OverlayController::new_for_tests_in_process(),
    );
    let session = open(&daemon).await;

    let created = ok(&daemon, upsert(&session, "step-1")).await;
    assert!(created.accepted, "{:?}", created.diagnostics);
    assert_eq!(created.generation, Some(1));
    assert_eq!(created.marks.len(), 1);
    let mark = &created.marks[0];
    assert_eq!(mark.id, "step-1", "the store prefix must never leak");
    assert_eq!(mark.kind, GuidanceMarkKindTag::Point);
    assert_eq!(mark.authority, GuidanceAuthority::GuideOnly);
    assert!(created.timing.host_round_trip_us.is_some());

    let removed = ok(
        &daemon,
        MacGuidanceAction::Remove {
            session_id: session.0.clone(),
            caller_token: session.1.clone(),
            mark_id: "step-1".into(),
            wait_ms: None,
        },
    )
    .await;
    assert!(removed.accepted);
    assert!(removed.marks.is_empty());

    let closed = ok(
        &daemon,
        MacGuidanceAction::Close {
            session_id: session.0.clone(),
            caller_token: session.1.clone(),
            wait_ms: None,
        },
    )
    .await;
    assert!(closed.accepted);
    assert_eq!(
        error_code(&daemon, status(&session)).await,
        "SKY_CUA_GUIDANCE_UNKNOWN_SESSION"
    );

    assert_eq!(
        backend.actions.load(Ordering::SeqCst),
        0,
        "no input dispatch"
    );
    assert_eq!(
        backend.presence.load(Ordering::SeqCst),
        0,
        "no presence hold"
    );
    assert_eq!(
        backend.window_reads.load(Ordering::SeqCst),
        0,
        "no window probe"
    );
}

#[tokio::test]
async fn foreign_caller_cannot_mutate_clear_or_read_another_sessions_marks() {
    let daemon = guidance_daemon(mac_backend(), OverlayController::new_for_tests_in_process());
    let owner = open(&daemon).await;
    let foreign = open(&daemon).await;
    assert_ne!(owner.0, foreign.0);
    assert!(ok(&daemon, upsert(&owner, "target")).await.accepted);

    // Owner's session ID with the foreign token: refused before the host.
    let stolen = (owner.0.clone(), foreign.1.clone());
    for action in [
        upsert(&stolen, "target"),
        MacGuidanceAction::Remove {
            session_id: stolen.0.clone(),
            caller_token: stolen.1.clone(),
            mark_id: "target".into(),
            wait_ms: None,
        },
        MacGuidanceAction::ClearSession {
            session_id: stolen.0.clone(),
            caller_token: stolen.1.clone(),
            generation: None,
            wait_ms: None,
        },
        MacGuidanceAction::ClearAll {
            session_id: stolen.0.clone(),
            caller_token: stolen.1.clone(),
            wait_ms: None,
        },
        MacGuidanceAction::Close {
            session_id: stolen.0.clone(),
            caller_token: stolen.1.clone(),
            wait_ms: None,
        },
        status(&stolen),
    ] {
        assert_eq!(
            error_code(&daemon, action).await,
            "SKY_CUA_GUIDANCE_NOT_OWNER"
        );
    }

    // The same caller-chosen mark ID lives in a separate namespace.
    let theirs = ok(&daemon, upsert(&foreign, "target")).await;
    assert!(theirs.accepted, "{:?}", theirs.diagnostics);
    assert_eq!(
        theirs.marks.len(),
        1,
        "foreign status shows only its own mark"
    );

    // The foreign caller's clear_all touches only its own marks.
    let cleared = ok(
        &daemon,
        MacGuidanceAction::ClearAll {
            session_id: foreign.0.clone(),
            caller_token: foreign.1.clone(),
            wait_ms: None,
        },
    )
    .await;
    assert!(cleared.marks.is_empty());
    assert_eq!(cleared.host.active_mark_count, 1);

    let mine = ok(&daemon, status(&owner)).await;
    assert_eq!(mine.marks.len(), 1);
    assert_eq!(mine.marks[0].id, "target");

    // Token-less status reports capabilities but no one's marks.
    let anonymous = ok(
        &daemon,
        MacGuidanceAction::Status {
            session_id: None,
            caller_token: None,
        },
    )
    .await;
    assert!(anonymous.marks.is_empty());
    assert!(anonymous.session_id.is_none());
    assert!(anonymous.caller_token.is_none());
}

#[tokio::test]
async fn pending_decision_marks_are_feedback_only_and_resolve_by_decision() {
    let daemon = guidance_daemon(mac_backend(), OverlayController::new_for_tests_in_process());
    let session = open(&daemon).await;
    let pending = ok(
        &daemon,
        MacGuidanceAction::PendingDecision {
            session_id: session.0.clone(),
            caller_token: session.1.clone(),
            mark_id: "approve-send".into(),
            decision_id: "dec-1".into(),
            bounds: GuidanceRect {
                x: 100.0,
                y: 100.0,
                width: 80.0,
                height: 30.0,
            },
            target: GuidanceTargetRef::default(),
            screen_id: None,
            anchor: GuidanceAnchor::DesktopLogical,
            action_hint: Some("Approve Send".into()),
            ttl_ms: Some(5_000),
            require_capture_exclusion: Some(false),
            wait_ms: None,
        },
    )
    .await;
    assert!(pending.accepted, "{:?}", pending.diagnostics);
    let mark = &pending.marks[0];
    assert_eq!(mark.kind, GuidanceMarkKindTag::PendingDecision);
    assert_eq!(
        mark.authority,
        GuidanceAuthority::PendingDecisionFeedbackOnly
    );
    assert_eq!(mark.decision_id.as_deref(), Some("dec-1"));

    let resolved = ok(
        &daemon,
        MacGuidanceAction::ResolveDecision {
            session_id: session.0.clone(),
            caller_token: session.1.clone(),
            decision_id: "dec-1".into(),
            outcome: PendingDecisionOutcome::Refused,
            wait_ms: None,
        },
    )
    .await;
    assert!(resolved.accepted);
    assert!(resolved.marks.is_empty());
}

#[tokio::test]
async fn generations_are_monotonic_per_session() {
    let daemon = guidance_daemon(mac_backend(), OverlayController::new_for_tests_in_process());
    let session = open(&daemon).await;
    assert!(ok(&daemon, upsert(&session, "old")).await.accepted);
    let advanced = ok(
        &daemon,
        MacGuidanceAction::Upsert {
            session_id: session.0.clone(),
            caller_token: session.1.clone(),
            mark: point("new"),
            generation: Some(2),
            wait_ms: None,
        },
    )
    .await;
    assert!(advanced.accepted);
    assert_eq!(advanced.generation, Some(2));
    let ids: Vec<_> = advanced.marks.iter().map(|mark| mark.id.as_str()).collect();
    assert_eq!(
        ids,
        ["new"],
        "advancing the generation supersedes older marks"
    );

    let stale = MacGuidanceAction::Upsert {
        session_id: session.0.clone(),
        caller_token: session.1.clone(),
        mark: point("late"),
        generation: Some(1),
        wait_ms: None,
    };
    assert_eq!(
        error_code(&daemon, stale).await,
        "SKY_CUA_GUIDANCE_STALE_GENERATION"
    );
}

#[tokio::test]
async fn invalid_requests_and_session_limit_are_refused() {
    let daemon = guidance_daemon(mac_backend(), OverlayController::new_for_tests_in_process());
    let session = open(&daemon).await;
    let too_long = MacGuidanceAction::Remove {
        session_id: session.0.clone(),
        caller_token: session.1.clone(),
        mark_id: "x".repeat(64),
        wait_ms: None,
    };
    assert_eq!(
        error_code(&daemon, too_long).await,
        "SKY_CUA_INVALID_ARGUMENT"
    );
    for _ in 1..sky_cua_platform::model::MAC_GUIDANCE_MAX_SESSIONS {
        open(&daemon).await;
    }
    assert_eq!(
        error_code(&daemon, MacGuidanceAction::Open { idle_ttl_ms: None }).await,
        "SKY_CUA_GUIDANCE_SESSION_LIMIT"
    );
}

#[tokio::test]
async fn present_wait_is_bounded_when_no_frame_lands() {
    // The in-process host never presents, so the wait must give up on time.
    let daemon = guidance_daemon(mac_backend(), OverlayController::new_for_tests_in_process());
    let session = open(&daemon).await;
    let started = std::time::Instant::now();
    let result = ok(
        &daemon,
        MacGuidanceAction::Upsert {
            session_id: session.0.clone(),
            caller_token: session.1.clone(),
            mark: point("unseen"),
            generation: None,
            wait_ms: Some(100),
        },
    )
    .await;
    assert!(result.accepted);
    assert_eq!(result.timing.presented, Some(false));
    assert!(result.timing.first_paint_us.is_none());
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_overlay_host_never_blocks_the_desktop_lane() {
    let backend = mac_backend();
    let daemon = Arc::new(guidance_daemon(
        backend.clone(),
        OverlayController::new_for_tests_stalled(Duration::from_secs(2)),
    ));

    let stalled = {
        let daemon = daemon.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let response = guidance(&daemon, MacGuidanceAction::Open { idle_ttl_ms: None }).await;
            (response, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;

    // A desktop-lane request completes while the guidance host is wedged.
    let started = std::time::Instant::now();
    let windows = tokio::time::timeout(
        Duration::from_millis(500),
        daemon.handle(ServiceRequest::ListWindows),
    )
    .await
    .expect("the desktop lane must not wait on guidance");
    assert!(matches!(windows, ServiceResponse::ListWindows { .. }));
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(backend.window_reads.load(Ordering::SeqCst), 1);

    let (response, elapsed) = stalled.await.unwrap();
    match response {
        ServiceResponse::Error { code, .. } => {
            assert_eq!(code, "SKY_CUA_GUIDANCE_HOST_UNAVAILABLE");
        }
        other => panic!("expected host unavailable, got {other:?}"),
    }
    assert!(
        elapsed < Duration::from_millis(1_500),
        "guidance waits are bounded: {elapsed:?}"
    );
}

#[test]
fn guidance_never_holds_session_presence() {
    let request = ServiceRequest::MacGuidance {
        context: context(),
        action: Box::new(MacGuidanceAction::Open { idle_ttl_ms: None }),
    };
    assert!(!request_should_hold_presence(&request));
}
