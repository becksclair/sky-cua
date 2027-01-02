//! `LaunchInstalledApplication`: the service-side opt-in, the bounded wait for
//! one launched window, and the exact-window destination AppShot.

use sky_cua_platform::backend::ActionTargeting;
use sky_cua_platform::config::{MACHINE_CONFIG_PATH_ENV, MACOS_APP_LAUNCH_ENV};
use sky_cua_platform::model::DiagnosticEntry;

use super::*;

const BUNDLE_ID: &str = "fake.app";
const LAUNCHED_PID: u32 = 42;

/// A backend whose launch result, window listings and focus are scripted per
/// test, counting every launch it is asked for.
#[derive(Debug, Clone)]
struct LaunchBackend {
    inner: FakeBackend,
    launch: Result<(u32, bool), (&'static str, &'static str)>,
    window_app_id: Option<&'static str>,
    launches: Arc<AtomicUsize>,
    listings: Arc<AtomicUsize>,
    captures: Arc<AtomicUsize>,
    /// Listings returned before falling back to `windows`; `None` fails.
    script: Arc<std::sync::Mutex<std::collections::VecDeque<Option<Vec<WindowInfo>>>>>,
    windows: Vec<WindowInfo>,
    resolved_app_id: &'static str,
    focused: Option<WindowInfo>,
    listing_delay: Duration,
    focus_delay: Duration,
    resets: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl DesktopBackend for LaunchBackend {
    fn action_targeting(&self) -> ActionTargeting {
        ActionTargeting::RequestWindow
    }

    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        self.inner.probe_environment().await
    }

    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        Ok(Vec::new())
    }

    async fn launch_installed_application(
        &self,
        _bundle_id: &str,
    ) -> Result<sky_cua_platform::model::LaunchedApplication, BackendError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        match self.launch {
            Ok((pid, reused_running_instance)) => {
                Ok(sky_cua_platform::model::LaunchedApplication {
                    pid,
                    reused_running_instance,
                    window_app_id: self.window_app_id.map(Into::into),
                })
            }
            Err((code, message)) => Err(BackendError {
                code,
                message: message.into(),
            }),
        }
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>, BackendError> {
        self.listings.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.listing_delay).await;
        match self.script.lock().expect("script lock").pop_front() {
            Some(Some(windows)) => Ok(windows),
            Some(None) => Err(BackendError::new(
                BackendErrorCode::Internal,
                "scripted listing failure",
            )),
            None => Ok(self.windows.clone()),
        }
    }

    async fn focused_window(&self) -> Result<Option<WindowInfo>, BackendError> {
        tokio::time::sleep(self.focus_delay).await;
        Ok(self.focused.clone())
    }

    async fn reset_desktop_session_state(&self) {
        self.resets.fetch_add(1, Ordering::SeqCst);
    }

    async fn resolve_window_target(
        &self,
        target: &WindowTarget,
    ) -> Result<WindowInfo, BackendError> {
        let mut window = self.inner.resolve_window_target(target).await?;
        window.app_id = Some(self.resolved_app_id.to_string());
        Ok(window)
    }

    async fn get_app_state(
        &self,
        selector: Option<AppSelector>,
        capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        self.inner.get_app_state(selector, capture_screen).await
    }

    async fn get_app_state_for_window(
        &self,
        window: &WindowInfo,
        capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        // macOS reads the tree and pixels together for an AX-text AppShot.
        if capture_screen == CaptureScreenMode::Always {
            self.captures.fetch_add(1, Ordering::SeqCst);
        }
        self.inner
            .get_app_state_for_window(window, capture_screen)
            .await
    }

    async fn screenshot(
        &self,
        target: Option<WindowTarget>,
        display_target: Option<DisplayTarget>,
    ) -> Result<AppStateSnapshot, BackendError> {
        self.captures.fetch_add(1, Ordering::SeqCst);
        self.inner.screenshot(target, display_target).await
    }

    async fn execute_action(&self, request: ActionRequest) -> Result<ActionOutcome, BackendError> {
        self.inner.execute_action(request).await
    }
}

struct Launch {
    backend: LaunchBackend,
    dir: PathBuf,
    env: Env,
}

impl Launch {
    /// A cold launch of pid 42 whose one window is the fake window, with the
    /// opt-in written to a private machine config.
    fn new(name: &str) -> Self {
        let dir = unique_temp_dir(name);
        let source = dir.join("window.png");
        std::fs::write(&source, b"deterministic-window-image").expect("write source image");
        let mut capture = capture_with_path(&source);
        capture.capture_scope = CaptureScope::Window;
        set_opt_in(&dir, Some(true));
        // Keeps AppShot artifacts in this fixture's directory.
        let env = Env::process()
            .with("XDG_RUNTIME_DIR", &dir)
            .with(MACHINE_CONFIG_PATH_ENV, machine_config(&dir))
            .without(MACOS_APP_LAUNCH_ENV);
        Self {
            env,
            backend: LaunchBackend {
                inner: FakeBackend {
                    snapshot: snapshot(Some(capture), Vec::new()),
                    outcome: success_outcome(),
                    presence: None,
                    recorded_action: None,
                },
                launch: Ok((LAUNCHED_PID, false)),
                window_app_id: None,
                launches: Arc::new(AtomicUsize::new(0)),
                listings: Arc::new(AtomicUsize::new(0)),
                captures: Arc::new(AtomicUsize::new(0)),
                script: Arc::default(),
                windows: vec![fake_window()],
                resolved_app_id: BUNDLE_ID,
                focused: Some(fake_window()),
                listing_delay: Duration::ZERO,
                focus_delay: Duration::ZERO,
                resets: Arc::default(),
            },
            dir,
        }
    }

    async fn run(&self, bundle_id: &str) -> ServiceResponse {
        self.run_on(&self.daemon(), bundle_id).await
    }

    fn daemon(&self) -> ServiceDaemon {
        daemon_with_backend(Box::new(self.backend.clone())).with_env(self.env.clone())
    }

    async fn run_on(&self, daemon: &ServiceDaemon, bundle_id: &str) -> ServiceResponse {
        daemon
            .handle(ServiceRequest::LaunchInstalledApplication {
                bundle_id: bundle_id.to_string(),
            })
            .await
    }

    /// AppShot artifacts this fixture's captures left on disk.
    fn artifacts(&self) -> Vec<PathBuf> {
        std::fs::read_dir(sky_cua_platform::appshot_artifacts_dir_with_env(&self.env))
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default()
    }

    fn launches(&self) -> usize {
        self.backend.launches.load(Ordering::SeqCst)
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn machine_config(dir: &Path) -> PathBuf {
    dir.join("sky-cua.toml")
}

/// Writes the fixture's machine config with the given opt-in.
fn set_opt_in(dir: &Path, enabled: Option<bool>) {
    let text = enabled
        .map(|enabled| format!("macos_app_launch = {enabled}\n"))
        .unwrap_or_default();
    std::fs::write(machine_config(dir), text).expect("write machine config");
}

fn window(id: &str, pid: u32, focused: bool) -> WindowInfo {
    WindowInfo {
        window_id: id.to_string(),
        pid: Some(pid),
        focused,
        ..fake_window()
    }
}

struct Launched {
    pid: u32,
    appshot: Option<Box<AppShotEnvelope>>,
    diagnostics: Vec<DiagnosticEntry>,
    reused: bool,
    frontmost: Option<bool>,
}

fn launched(response: ServiceResponse) -> Launched {
    match response {
        ServiceResponse::LaunchApplication {
            pid,
            destination_appshot,
            diagnostics,
            reused_running_instance,
            frontmost,
        } => Launched {
            pid,
            appshot: destination_appshot,
            diagnostics,
            reused: reused_running_instance,
            frontmost,
        },
        other => panic!("expected a launch result, got {other:?}"),
    }
}

fn unavailable_reason(diagnostics: &[DiagnosticEntry]) -> String {
    let [diagnostic] = diagnostics else {
        panic!("expected one diagnostic, got {diagnostics:?}");
    };
    assert_eq!(diagnostic.code, "DestinationAppShotUnavailable");
    let details: serde_json::Value =
        serde_json::from_str(diagnostic.details.as_deref().expect("details")).expect("json");
    details["reason"].as_str().expect("reason").to_string()
}

fn refusal_code(response: ServiceResponse) -> String {
    match response {
        ServiceResponse::Error { code, .. } => code,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn cold_launch_attaches_the_exact_launched_window() {
    let fixture = Launch::new("launch-cold");
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert_eq!(fixture.backend.captures.load(Ordering::SeqCst), 1);
    assert_eq!(result.pid, LAUNCHED_PID);
    assert!(!result.reused);
    assert_eq!(result.frontmost, Some(true));
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let appshot = result.appshot.expect("destination AppShot");
    let AppShotCapture::Desktop {
        window_id, app_id, ..
    } = &appshot.capture
    else {
        panic!("expected a desktop AppShot");
    };
    assert_eq!(window_id, &fake_window().window_id);
    assert_eq!(app_id, BUNDLE_ID);
    assert_eq!(fixture.launches(), 1);
}

#[tokio::test]
async fn warm_reuse_is_reported_and_still_resolves_its_window() {
    let mut fixture = Launch::new("launch-warm");
    fixture.backend.launch = Ok((LAUNCHED_PID, true));
    fixture.backend.focused = Some(window("other", 7, true));
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert!(result.reused);
    assert_eq!(result.frontmost, Some(false));
    assert!(result.appshot.is_some());
    assert_eq!(fixture.launches(), 1);
}

#[tokio::test]
async fn a_launch_without_a_window_keeps_the_pid_and_never_relaunches() {
    let mut fixture = Launch::new("launch-no-window");
    // A focused decoy from another app must not stand in for the launch.
    fixture.backend.windows = vec![window("decoy", 7, true)];
    fixture.backend.focused = None;
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert_eq!(result.pid, LAUNCHED_PID);
    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "no_window");
    assert_eq!(result.frontmost, None);
    assert_eq!(fixture.launches(), 1);
    assert!(fixture.backend.listings.load(Ordering::SeqCst) > 1);
}

#[tokio::test]
async fn a_listing_in_flight_when_the_wait_ends_is_allowed_to_finish() {
    let mut fixture = Launch::new("launch-slow-listing");
    // The second listing starts inside the 200 ms wait and ends after it.
    fixture.backend.windows = vec![window("decoy", 7, true)];
    fixture.backend.listing_delay = Duration::from_millis(150);
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert_eq!(unavailable_reason(&result.diagnostics), "no_window");
    assert_eq!(fixture.backend.resets.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.launches(), 1);
}

#[tokio::test]
async fn a_stalled_focus_read_returns_promptly_and_preserves_the_action_target() {
    let mut fixture = Launch::new("launch-slow-focus");
    fixture.backend.focus_delay = Duration::from_secs(30);
    fixture.backend.inner.snapshot.focused_app = Some(fake_focused_app());
    let daemon = fixture.daemon();
    let started = std::time::Instant::now();
    let result = launched(fixture.run_on(&daemon, BUNDLE_ID).await);

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(result.pid, LAUNCHED_PID);
    assert_eq!(result.frontmost, None);
    let appshot = result.appshot.expect("destination AppShot");
    // On macOS a session reset clears the window retained for this snapshot.
    assert_eq!(fixture.backend.resets.load(Ordering::SeqCst), 0);

    let mut click = request(ActionName::Click, json!({"x": 10, "y": 10}));
    click.appshot_id = Some(appshot.appshot_id);
    match daemon
        .handle(ServiceRequest::ExecuteAction {
            request: Box::new(click),
        })
        .await
    {
        ServiceResponse::ExecuteAction { outcome } => assert!(outcome.success),
        other => panic!("expected the destination AppShot to authorize the click, got {other:?}"),
    }
    assert_eq!(fixture.backend.captures.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn several_launched_windows_attach_no_destination() {
    let mut fixture = Launch::new("launch-multiple");
    fixture.backend.windows = vec![
        window("w-1", LAUNCHED_PID, false),
        window("w-2", LAUNCHED_PID, false),
        window("decoy", 7, true),
    ];
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "multiple_windows");
    assert!(
        result.diagnostics[0]
            .details
            .as_deref()
            .unwrap()
            .contains("w-2")
    );
    assert_eq!(fixture.launches(), 1);
}

#[tokio::test]
async fn hidden_launched_windows_are_not_destinations() {
    let mut fixture = Launch::new("launch-hidden");
    fixture.backend.windows = vec![WindowInfo {
        hidden: true,
        ..fake_window()
    }];
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "no_window");
}

#[tokio::test]
async fn a_capture_of_another_application_is_discarded() {
    let mut fixture = Launch::new("launch-identity");
    fixture.backend.resolved_app_id = "decoy.app";
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert_eq!(result.pid, LAUNCHED_PID);
    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "identity_mismatch");
}

#[tokio::test]
async fn windows_may_report_the_id_the_backend_found_instead_of_the_requested_one() {
    let mut fixture = Launch::new("launch-window-id");
    fixture.backend.window_app_id = Some(BUNDLE_ID);
    let result = launched(fixture.run("requested.entry").await);

    assert_eq!(result.pid, LAUNCHED_PID);
    assert!(result.appshot.is_some());
}

#[tokio::test]
async fn a_listed_window_of_another_application_is_never_captured() {
    let mut fixture = Launch::new("launch-listed-identity");
    fixture.backend.windows = vec![WindowInfo {
        app_id: Some("decoy.app".into()),
        ..fake_window()
    }];
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "identity_mismatch");
    assert_eq!(fixture.backend.captures.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_failed_listing_breaks_window_stability() {
    let fixture = Launch::new("launch-flaky-listing");
    fixture.backend.script.lock().unwrap().extend([
        Some(vec![fake_window()]),
        None,
        Some(vec![fake_window()]),
    ]);
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert!(result.appshot.is_some(), "{:?}", result.diagnostics);
    // Two identical samples after the failure, not one either side of it,
    // then the post-capture ownership check.
    assert_eq!(fixture.backend.listings.load(Ordering::SeqCst), 5);
}

/// A daemon whose current action snapshot is a marker from an earlier capture.
async fn daemon_with_previous_snapshot(fixture: &Launch) -> ServiceDaemon {
    let daemon = fixture.daemon();
    let mut previous = fixture.backend.inner.snapshot.clone();
    previous.snapshot_id = "previous".into();
    daemon.snapshots.lock().await.store(previous);
    daemon
}

#[tokio::test]
async fn a_published_destination_replaces_the_action_snapshot_and_keeps_its_artifact() {
    let fixture = Launch::new("launch-publish");
    let daemon = daemon_with_previous_snapshot(&fixture).await;
    let result = launched(fixture.run_on(&daemon, BUNDLE_ID).await);

    let appshot = result.appshot.expect("destination AppShot");
    let snapshots = daemon.snapshots.lock().await;
    assert_ne!(snapshots.latest_snapshot_id(), Some("previous"));
    assert!(snapshots.appshot(&appshot.appshot_id).is_some());
    assert_eq!(fixture.artifacts().len(), 1, "{:?}", fixture.artifacts());
}

#[tokio::test]
async fn a_window_that_changes_owner_during_capture_is_never_published() {
    let mut fixture = Launch::new("launch-owner-changed");
    // Two stable samples of the launched window, then another owner.
    fixture
        .backend
        .script
        .lock()
        .unwrap()
        .extend([Some(vec![fake_window()]), Some(vec![fake_window()])]);
    fixture.backend.windows = vec![window(&fake_window().window_id, 7, true)];
    let daemon = daemon_with_previous_snapshot(&fixture).await;
    let result = launched(fixture.run_on(&daemon, BUNDLE_ID).await);

    assert_eq!(result.pid, LAUNCHED_PID);
    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "identity_mismatch");
    assert_eq!(fixture.backend.captures.load(Ordering::SeqCst), 1);
    assert_eq!(
        daemon.snapshots.lock().await.latest_snapshot_id(),
        Some("previous")
    );
    assert!(fixture.artifacts().is_empty(), "{:?}", fixture.artifacts());
}

#[tokio::test]
async fn a_sibling_window_appearing_during_capture_is_never_published() {
    let mut fixture = Launch::new("launch-sibling-appeared");
    fixture
        .backend
        .script
        .lock()
        .unwrap()
        .extend([Some(vec![fake_window()]), Some(vec![fake_window()])]);
    fixture.backend.windows = vec![fake_window(), window("sibling", LAUNCHED_PID, false)];
    let daemon = daemon_with_previous_snapshot(&fixture).await;
    let result = launched(fixture.run_on(&daemon, BUNDLE_ID).await);

    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "multiple_windows");
    assert_eq!(fixture.backend.captures.load(Ordering::SeqCst), 1);
    assert_eq!(
        daemon.snapshots.lock().await.latest_snapshot_id(),
        Some("previous")
    );
    assert!(fixture.artifacts().is_empty(), "{:?}", fixture.artifacts());
}

#[tokio::test]
async fn a_window_that_reports_another_application_after_capture_is_never_published() {
    let mut fixture = Launch::new("launch-app-changed");
    fixture
        .backend
        .script
        .lock()
        .unwrap()
        .extend([Some(vec![fake_window()]), Some(vec![fake_window()])]);
    fixture.backend.windows = vec![WindowInfo {
        app_id: Some("other.app".into()),
        ..fake_window()
    }];
    let daemon = daemon_with_previous_snapshot(&fixture).await;
    let result = launched(fixture.run_on(&daemon, BUNDLE_ID).await);

    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "identity_mismatch");
    assert_eq!(
        daemon.snapshots.lock().await.latest_snapshot_id(),
        Some("previous")
    );
    assert!(fixture.artifacts().is_empty(), "{:?}", fixture.artifacts());
}

#[tokio::test]
async fn an_unverifiable_capture_is_never_published() {
    let fixture = Launch::new("launch-recheck-failed");
    fixture.backend.script.lock().unwrap().extend([
        Some(vec![fake_window()]),
        Some(vec![fake_window()]),
        None,
    ]);
    let daemon = daemon_with_previous_snapshot(&fixture).await;
    let result = launched(fixture.run_on(&daemon, BUNDLE_ID).await);

    assert!(result.appshot.is_none());
    assert_eq!(
        unavailable_reason(&result.diagnostics),
        "capture_unverified"
    );
    assert_eq!(
        daemon.snapshots.lock().await.latest_snapshot_id(),
        Some("previous")
    );
    assert!(fixture.artifacts().is_empty(), "{:?}", fixture.artifacts());
}

#[tokio::test]
async fn a_busy_desktop_refuses_before_launching() {
    let fixture = Launch::new("launch-busy");
    let daemon = fixture.daemon();
    let _held = daemon.desktop_lane.lock().await;
    let response = fixture.run_on(&daemon, BUNDLE_ID).await;

    let ServiceResponse::Error { code, .. } = response else {
        panic!("expected a refusal, got {response:?}");
    };
    assert_eq!(code, "DesktopBusy");
    assert_eq!(fixture.launches(), 0);
}

#[tokio::test]
async fn an_opt_out_while_queued_for_the_desktop_prevents_the_launch() {
    let fixture = Launch::new("launch-queued-opt-out");
    let daemon = fixture.daemon();
    let held = daemon.desktop_lane.lock().await;
    let (response, ()) = tokio::join!(fixture.run_on(&daemon, BUNDLE_ID), async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        set_opt_in(&fixture.dir, Some(false));
        drop(held);
    });

    let ServiceResponse::Error { code, .. } = response else {
        panic!("expected a refusal, got {response:?}");
    };
    assert_eq!(code, "MacosAppLaunchDisabled");
    assert_eq!(fixture.launches(), 0);
}

#[tokio::test]
async fn a_failed_exact_capture_keeps_the_launch_result() {
    let mut fixture = Launch::new("launch-capture-denied");
    fixture.backend.inner.snapshot.capture = None;
    let result = launched(fixture.run(BUNDLE_ID).await);

    assert_eq!(result.pid, LAUNCHED_PID);
    assert!(result.appshot.is_none());
    assert_eq!(unavailable_reason(&result.diagnostics), "capture_failed");
    assert_eq!(fixture.launches(), 1);
}

#[tokio::test]
async fn launch_is_refused_without_the_machine_opt_in() {
    let fixture = Launch::new("launch-opt-out");
    set_opt_in(&fixture.dir, None);
    assert_eq!(
        refusal_code(fixture.run(BUNDLE_ID).await),
        "MacosAppLaunchDisabled"
    );
    set_opt_in(&fixture.dir, Some(false));
    assert_eq!(
        refusal_code(fixture.run(BUNDLE_ID).await),
        "MacosAppLaunchDisabled"
    );
    assert_eq!(fixture.launches(), 0);
}

#[tokio::test]
async fn an_opt_out_applies_to_a_running_service() {
    let fixture = Launch::new("launch-live-opt-out");
    let daemon = fixture.daemon();
    let request = ServiceRequest::LaunchInstalledApplication {
        bundle_id: BUNDLE_ID.to_string(),
    };
    assert!(matches!(
        daemon.handle(request.clone()).await,
        ServiceResponse::LaunchApplication { .. }
    ));
    set_opt_in(&fixture.dir, Some(false));
    assert_eq!(
        refusal_code(daemon.handle(request).await),
        "MacosAppLaunchDisabled"
    );
    assert_eq!(fixture.launches(), 1);
}

#[tokio::test]
async fn an_invalid_config_after_startup_refuses_without_quoting_it() {
    let fixture = Launch::new("launch-invalid-config");
    let daemon = fixture.daemon();
    std::fs::write(
        fixture.dir.join("sky-cua.toml"),
        "macos_app_launch = true\nprivate-marker-7f3a = [unterminated\n",
    )
    .unwrap();
    let response = daemon
        .handle(ServiceRequest::LaunchInstalledApplication {
            bundle_id: BUNDLE_ID.to_string(),
        })
        .await;
    let ServiceResponse::Error { code, message, .. } = response else {
        panic!("expected a refusal, got {response:?}");
    };
    assert_eq!(code, "MacosAppLaunchDisabled");
    assert!(!message.contains("private-marker-7f3a"), "{message}");
    assert!(!message.contains("unterminated"), "{message}");
    assert_eq!(fixture.launches(), 0);
}

#[tokio::test]
async fn the_process_veto_overrides_the_opt_in() {
    let mut fixture = Launch::new("launch-veto");
    fixture.env = fixture.env.clone().with(MACOS_APP_LAUNCH_ENV, "0");
    assert_eq!(
        refusal_code(fixture.run(BUNDLE_ID).await),
        "MacosAppLaunchDisabled"
    );
    assert_eq!(fixture.launches(), 0);
}

#[tokio::test]
async fn invalid_selectors_never_reach_the_backend() {
    let fixture = Launch::new("launch-invalid");
    for selector in [
        "",
        "TextEdit",
        "/Applications/TextEdit.app",
        "open -a TextEdit",
    ] {
        assert_eq!(refusal_code(fixture.run(selector).await), "InvalidRequest");
    }
    assert_eq!(fixture.launches(), 0);
}

#[tokio::test]
async fn backend_launch_failures_are_reported_without_window_probing() {
    let mut fixture = Launch::new("launch-failure");
    fixture.backend.launch = Err(("ApplicationAmbiguous", "two copies are registered"));
    assert_eq!(
        refusal_code(fixture.run(BUNDLE_ID).await),
        "ApplicationAmbiguous"
    );
    assert_eq!(fixture.backend.listings.load(Ordering::SeqCst), 0);
}

#[test]
fn installed_application_launch_is_never_retried_after_write() {
    assert!(
        !ServiceRequest::LaunchInstalledApplication {
            bundle_id: BUNDLE_ID.into()
        }
        .is_idempotent()
    );
}
