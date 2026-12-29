//! Daemon-held session presence under concurrency, partial acquisition,
//! read-only polling, in-flight work and idle expiry. The backend reports
//! what a power provider would hold; time is driven by short idle windows and
//! explicit watchdog ticks.

use super::*;

const IDLE: Duration = Duration::from_millis(40);
const PAST_IDLE: Duration = Duration::from_millis(120);

/// A backend that records presence calls, can fail the suspend resource a set
/// number of times, and can park `list_apps` until the test releases it.
#[derive(Debug, Clone, Default)]
struct PresenceLifecycleBackend {
    ensures: Arc<std::sync::Mutex<Vec<SessionPresenceIntent>>>,
    releases: Arc<AtomicUsize>,
    suspend_failures_left: Arc<AtomicUsize>,
    release_failures_left: Arc<AtomicUsize>,
    suspend_held: Arc<AtomicBool>,
    lock_held: Arc<AtomicBool>,
    park_list_apps: Arc<AtomicBool>,
    list_apps_started: Arc<Notify>,
    list_apps_release: Arc<Notify>,
    wakes: Arc<AtomicUsize>,
    stays_asleep: Arc<AtomicBool>,
    park_wake: Arc<AtomicBool>,
    wake_started: Arc<Notify>,
}

impl PresenceLifecycleBackend {
    fn ensures(&self) -> Vec<SessionPresenceIntent> {
        self.ensures.lock().expect("ensures lock").clone()
    }

    fn release_calls(&self) -> usize {
        self.releases.load(Ordering::SeqCst)
    }

    fn status(&self, detail: &str) -> SessionPresenceStatus {
        SessionPresenceStatus {
            backend: "presence-lifecycle-fake".to_string(),
            supported: true,
            unlock_supported: false,
            locked: None,
            lock_inhibited: self.lock_held.load(Ordering::SeqCst),
            suspend_inhibited: self.suspend_held.load(Ordering::SeqCst),
            detail: detail.to_string(),
        }
    }
}

#[async_trait::async_trait]
impl DesktopBackend for PresenceLifecycleBackend {
    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        Ok(snapshot(None, Vec::new()).environment)
    }

    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        if self.park_list_apps.load(Ordering::SeqCst) {
            let release = self.list_apps_release.notified();
            self.list_apps_started.notify_one();
            release.await;
        }
        Ok(Vec::new())
    }

    async fn get_app_state(
        &self,
        _selector: Option<AppSelector>,
        _capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        Ok(snapshot(None, Vec::new()))
    }

    async fn execute_action(&self, _request: ActionRequest) -> Result<ActionOutcome, BackendError> {
        Ok(success_outcome())
    }

    async fn ensure_session_presence(
        &self,
        intent: SessionPresenceIntent,
    ) -> Result<SessionPresenceStatus, BackendError> {
        self.ensures.lock().expect("ensures lock").push(intent);
        if intent.inhibit_lock {
            self.lock_held.store(true, Ordering::SeqCst);
        }
        if intent.inhibit_suspend {
            let failures = self.suspend_failures_left.load(Ordering::SeqCst);
            if failures > 0 {
                self.suspend_failures_left
                    .store(failures - 1, Ordering::SeqCst);
            } else {
                self.suspend_held.store(true, Ordering::SeqCst);
            }
        }
        Ok(self.status("ensured"))
    }

    async fn release_session_presence(
        &self,
        _relock: bool,
    ) -> Result<SessionPresenceStatus, BackendError> {
        self.releases.fetch_add(1, Ordering::SeqCst);
        let failures = self.release_failures_left.load(Ordering::SeqCst);
        if failures > 0 {
            self.release_failures_left
                .store(failures - 1, Ordering::SeqCst);
            self.lock_held.store(false, Ordering::SeqCst);
            return Ok(self.status("suspend release failed"));
        }
        self.lock_held.store(false, Ordering::SeqCst);
        self.suspend_held.store(false, Ordering::SeqCst);
        Ok(self.status("released"))
    }

    async fn session_presence_status(&self) -> SessionPresenceStatus {
        self.status("status")
    }

    async fn wake_displays(&self) -> Result<bool, BackendError> {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        if self.park_wake.load(Ordering::SeqCst) {
            self.wake_started.notify_one();
            std::future::pending::<()>().await;
        }
        if self.stays_asleep.load(Ordering::SeqCst) {
            return Err(BackendError::new(
                BackendErrorCode::CaptureFrameBlank,
                "the display is asleep",
            ));
        }
        Ok(true)
    }
}

fn enabled_config(unlock: bool) -> SessionPresenceConfig {
    SessionPresenceConfig {
        enabled: true,
        idle_release: IDLE,
        unlock,
        relock: false,
        inhibit_lock: true,
        inhibit_suspend: true,
    }
}

fn presence_daemon(backend: &PresenceLifecycleBackend, unlock: bool) -> Arc<ServiceDaemon> {
    Arc::new(daemon_with_backend_and_presence_config(
        Box::new(backend.clone()),
        enabled_config(unlock),
    ))
}

async fn desktop_work(daemon: &ServiceDaemon) {
    match daemon.handle(ServiceRequest::ListApps).await {
        ServiceResponse::ListApps { .. } => {}
        other => panic!("unexpected list apps response: {other:?}"),
    }
}

#[tokio::test]
async fn background_only_actions_do_not_acquire_or_extend_a_presence_hold() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, true);
    let click =
        authorized_action_request(&daemon, ActionName::Click, json!({"x": 1, "y": 2})).await;
    for frame in [
        ServiceRequest::ActivateWindow {
            target: WindowTarget {
                window_id: Some("34".into()),
                ..Default::default()
            },
            context: None,
            background_only: true,
        },
        ServiceRequest::McpAction {
            request: Box::new(click.clone()),
            background_only: true,
        },
        serde_json::from_value(json!({
            "type": "mac_action", "window": {"window_id": "34", "pid": 42},
            "context": {"session_id": "ours", "turn_id": "act", "appshot_id": "expired"},
            "snapshot_id": "snap", "operation": {"kind": "activate_window"},
            "background_only": true
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "type": "mac_appshot", "target": {"window_id": "34", "pid": 42},
            "context": {"session_id": "ours", "turn_id": "look"},
            "request_id": "look", "background_only": true
        }))
        .unwrap(),
    ] {
        assert!(matches!(
            daemon.handle(frame.clone()).await,
            ServiceResponse::Error { .. }
        ));
        assert!(backend.ensures().is_empty(), "{frame:?} requested a hold");
        assert!(daemon.track_session_presence_activity(&frame).is_none());
    }

    daemon
        .handle(ServiceRequest::McpAction {
            request: Box::new(click),
            background_only: false,
        })
        .await;
    assert_eq!(backend.ensures().len(), 1);
}

#[tokio::test]
async fn desktop_requests_wake_the_display_without_a_presence_hold() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = daemon_with_backend_and_presence_config(
        Box::new(backend.clone()),
        SessionPresenceConfig::disabled(),
    );
    let click =
        authorized_action_request(&daemon, ActionName::Click, json!({"x": 1, "y": 2})).await;
    let look = |capture_screen| ServiceRequest::GetAppState {
        selector: None,
        capture_screen,
    };
    let act = |background_only| ServiceRequest::McpAction {
        request: Box::new(click.clone()),
        background_only,
    };

    for (request, wakes) in [
        (look(CaptureScreenMode::Always), 1),
        (act(false), 1),
        (look(CaptureScreenMode::Never), 0),
        (act(true), 0),
        (ServiceRequest::ListApps, 0),
        (ServiceRequest::Health, 0),
    ] {
        let before = backend.wakes.load(Ordering::SeqCst);
        daemon.handle(request.clone()).await;
        let woke = backend.wakes.load(Ordering::SeqCst) - before;
        assert_eq!(woke, wakes, "{request:?}");
    }
    assert!(backend.ensures().is_empty());
}

fn screenshot_with(deadline_ms: u32) -> ServiceRequest {
    ServiceRequest::GetScreenshot {
        context: Some(CuaRequestContext {
            session_id: "session".into(),
            turn_id: "turn".into(),
            appshot_id: None,
            deadline_ms: Some(deadline_ms),
        }),
        mouse_size_px: None,
    }
}

fn error_code(response: &ServiceResponse) -> &str {
    match response {
        ServiceResponse::Error { code, .. } => code,
        _ => "",
    }
}

#[tokio::test]
async fn a_display_that_stays_asleep_refuses_what_needs_it() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);
    let click =
        authorized_action_request(&daemon, ActionName::Click, json!({"x": 1, "y": 2})).await;
    backend.stays_asleep.store(true, Ordering::SeqCst);

    let look = daemon
        .handle(ServiceRequest::GetAppState {
            selector: None,
            capture_screen: CaptureScreenMode::Always,
        })
        .await;
    assert_eq!(error_code(&look), "CaptureFrameBlank");

    let act = daemon
        .handle(ServiceRequest::McpAction {
            request: Box::new(click),
            background_only: false,
        })
        .await;
    assert_eq!(error_code(&act), "CaptureFrameBlank");

    let in_a_turn = daemon.handle(screenshot_with(30_000)).await;
    assert!(
        matches!(
            &in_a_turn,
            ServiceResponse::Error { code, session_id: Some(session), turn_id: Some(turn), .. }
                if code == "CaptureFrameBlank" && session == "session" && turn == "turn"
        ),
        "{in_a_turn:?}"
    );

    let list = daemon.handle(ServiceRequest::ListApps).await;
    assert_ne!(error_code(&list), "CaptureFrameBlank");
}

#[tokio::test(start_paused = true)]
async fn waking_a_display_ends_at_the_deadline_of_the_request() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);
    backend.park_wake.store(true, Ordering::SeqCst);

    let response = daemon.handle(screenshot_with(1_000)).await;

    assert_eq!(error_code(&response), "SKY_CUA_DEADLINE_EXCEEDED");
}

#[tokio::test]
async fn a_cancelled_request_does_not_wait_for_the_display() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);
    let click =
        authorized_action_request(&daemon, ActionName::Click, json!({"x": 1, "y": 2})).await;
    let act = || ServiceRequest::McpAction {
        request: Box::new(click.clone()),
        background_only: false,
    };
    backend.park_wake.store(true, Ordering::SeqCst);
    let peer = CuaCancellation::new();

    let request = daemon.handle_with_peer(act(), Some(peer.clone()));
    let cancel = async {
        backend.wake_started.notified().await;
        peer.cancel();
    };
    let (response, ()) = tokio::join!(request, cancel);
    assert_eq!(error_code(&response), "Cancelled", "{response:?}");

    daemon.handle_with_peer(act(), Some(peer)).await;
    assert_eq!(backend.wakes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_invalid_request_wakes_nothing() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);

    daemon.handle(screenshot_with(0)).await;

    assert_eq!(backend.wakes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn read_only_polls_do_not_pin_an_idle_hold() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);

    desktop_work(&daemon).await;
    assert_eq!(backend.ensures().len(), 1);

    let deadline = std::time::Instant::now() + PAST_IDLE * 2;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = daemon
            .handle(ServiceRequest::SessionPresence {
                action: SessionPresenceAction::Status,
            })
            .await;
        let _ = daemon.handle(ServiceRequest::Health).await;
        daemon.release_idle_session_presence_if_needed().await;
    }

    assert_eq!(
        backend.release_calls(),
        1,
        "status and health polls pinned the hold"
    );
    assert_eq!(
        backend.ensures().len(),
        1,
        "a read-only poll acquired presence"
    );
}

#[tokio::test]
async fn in_flight_task_keeps_its_hold_past_the_idle_window() {
    let backend = PresenceLifecycleBackend::default();
    backend.park_list_apps.store(true, Ordering::SeqCst);
    let daemon = presence_daemon(&backend, false);

    let started = backend.list_apps_started.notified();
    let task = tokio::spawn({
        let daemon = Arc::clone(&daemon);
        async move { desktop_work(&daemon).await }
    });
    started.await;

    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(
        backend.release_calls(),
        0,
        "a stale idle timer released an active task's hold"
    );

    backend.list_apps_release.notify_one();
    task.await.expect("desktop task");
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(
        backend.release_calls(),
        0,
        "idle must be measured from the end of the task"
    );

    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(backend.release_calls(), 1);
}

#[tokio::test]
async fn dropped_in_flight_request_stops_pinning_the_hold() {
    let backend = PresenceLifecycleBackend::default();
    backend.park_list_apps.store(true, Ordering::SeqCst);
    let daemon = presence_daemon(&backend, false);

    let started = backend.list_apps_started.notified();
    let task = tokio::spawn({
        let daemon = Arc::clone(&daemon);
        async move { desktop_work(&daemon).await }
    });
    started.await;
    task.abort();
    let _ = task.await;

    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(
        backend.release_calls(),
        1,
        "an aborted request kept its activity guard"
    );
}

#[tokio::test]
async fn partial_acquisition_retries_only_without_replaying_unlock() {
    let backend = PresenceLifecycleBackend::default();
    backend.suspend_failures_left.store(1, Ordering::SeqCst);
    let daemon = presence_daemon(&backend, true);

    desktop_work(&daemon).await;
    desktop_work(&daemon).await;
    desktop_work(&daemon).await;

    let ensures = backend.ensures();
    assert_eq!(
        ensures.len(),
        2,
        "partial hold must retry once, then stop: {ensures:?}"
    );
    assert!(
        ensures[0].unlock,
        "the first ensure in a hold carries unlock"
    );
    assert!(
        !ensures[1].unlock,
        "a partial-acquisition retry must not replay unlock"
    );
    assert!(ensures[1].inhibit_lock && ensures[1].inhibit_suspend);

    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(backend.release_calls(), 1);
}

#[tokio::test]
async fn unlock_only_hold_is_still_released_after_idle() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = Arc::new(daemon_with_backend_and_presence_config(
        Box::new(backend.clone()),
        SessionPresenceConfig {
            inhibit_lock: false,
            inhibit_suspend: false,
            ..enabled_config(true)
        },
    ));

    desktop_work(&daemon).await;
    desktop_work(&daemon).await;
    assert_eq!(backend.ensures().len(), 1);

    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(backend.release_calls(), 1);
}

#[tokio::test]
async fn concurrent_desktop_requests_acquire_once() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);

    let tasks = (0..8)
        .map(|_| {
            let daemon = Arc::clone(&daemon);
            tokio::spawn(async move { desktop_work(&daemon).await })
        })
        .collect::<Vec<_>>();
    for task in tasks {
        task.await.expect("desktop task");
    }

    assert_eq!(backend.ensures().len(), 1);
}

#[tokio::test]
async fn explicit_ensure_after_long_idle_gets_a_fresh_deadline_and_is_not_widened() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);
    tokio::time::sleep(PAST_IDLE).await;

    let narrow = SessionPresenceIntent {
        unlock: false,
        inhibit_lock: true,
        inhibit_suspend: false,
    };
    match daemon
        .handle(ServiceRequest::SessionPresence {
            action: SessionPresenceAction::Ensure(narrow),
        })
        .await
    {
        ServiceResponse::SessionPresence { status } => {
            assert!(status.lock_inhibited && !status.suspend_inhibited);
        }
        other => panic!("unexpected ensure response: {other:?}"),
    }
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(
        backend.release_calls(),
        0,
        "explicit ensure needs a fresh idle deadline"
    );

    let _ = daemon
        .handle(ServiceRequest::SessionPresence {
            action: SessionPresenceAction::Status,
        })
        .await;
    desktop_work(&daemon).await;
    assert_eq!(
        backend.ensures(),
        vec![narrow],
        "an explicit narrower hold was widened"
    );

    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(backend.release_calls(), 1);
}

#[tokio::test]
async fn explicit_release_ends_the_hold_and_the_next_task_reacquires() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);

    desktop_work(&daemon).await;
    match daemon
        .handle(ServiceRequest::SessionPresence {
            action: SessionPresenceAction::Release { relock: false },
        })
        .await
    {
        ServiceResponse::SessionPresence { status } => {
            assert!(!status.lock_inhibited && !status.suspend_inhibited);
        }
        other => panic!("unexpected release response: {other:?}"),
    }
    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    assert_eq!(
        backend.release_calls(),
        1,
        "the watchdog released an already released hold"
    );

    desktop_work(&daemon).await;
    assert_eq!(backend.ensures().len(), 2);
}

#[tokio::test]
async fn restarted_daemon_owns_nothing_until_new_work() {
    let backend = PresenceLifecycleBackend::default();
    let first = presence_daemon(&backend, false);
    desktop_work(&first).await;
    drop(first);

    let restarted = presence_daemon(&backend, false);
    tokio::time::sleep(PAST_IDLE).await;
    restarted.release_idle_session_presence_if_needed().await;
    assert_eq!(backend.release_calls(), 0);
}

#[tokio::test]
async fn failed_idle_release_is_retried_on_the_next_tick() {
    let backend = PresenceLifecycleBackend::default();
    backend.release_failures_left.store(1, Ordering::SeqCst);
    let daemon = presence_daemon(&backend, false);

    desktop_work(&daemon).await;
    tokio::time::sleep(PAST_IDLE).await;
    daemon.release_idle_session_presence_if_needed().await;
    daemon.release_idle_session_presence_if_needed().await;
    daemon.release_idle_session_presence_if_needed().await;

    assert_eq!(
        backend.release_calls(),
        2,
        "one failed release, one retry, then done"
    );
    assert!(!backend.status("check").suspend_inhibited);
}

#[tokio::test]
async fn client_lifecycle_requests_do_not_reacquire_after_release() {
    let backend = PresenceLifecycleBackend::default();
    let daemon = presence_daemon(&backend, false);

    desktop_work(&daemon).await;
    let _ = daemon
        .handle(ServiceRequest::SessionPresence {
            action: SessionPresenceAction::Release { relock: false },
        })
        .await;
    for request in [
        ServiceRequest::BrowserClientDisconnected {
            connection_id: "mcp-eof".to_string(),
        },
        ServiceRequest::CancelBrowserOperation {
            connection_id: "mcp-eof".to_string(),
            operation_id: "op".to_string(),
            reason: None,
        },
    ] {
        let _ = daemon.handle(request).await;
    }

    assert_eq!(
        backend.ensures().len(),
        1,
        "a client lifecycle request acquired presence"
    );
}
