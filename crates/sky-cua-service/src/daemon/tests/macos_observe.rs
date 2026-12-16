use super::*;
use sky_cua_macos::coords::desktop_rect;

fn mac_snapshot(source: &Path, fallback: bool, scale: Option<f64>) -> AppStateSnapshot {
    let mut capture = capture_with_path(source);
    capture.backend = CaptureBackendKind::ScreenCaptureKit;
    capture.capture_scope = CaptureScope::Window;
    // The parent ends at x=400. Its popover extends into a shifted capture.
    capture.source_logical_rect = fake_window().bounds;
    capture.logical_rect = Some(desktop_rect(100., 30., 480., 260.));
    capture.pixel_size = Some(PixelSize {
        width: 360,
        height: 195,
    });
    capture.logical_to_pixel_scale = scale;
    let element = ElementNode {
        element_index: 0,
        parent_index: None,
        role: if fallback { "window" } else { "button" }.into(),
        name: Some(if fallback { "Title" } else { "Known control" }.into()),
        description: None,
        value: None,
        text: None,
        numeric_value: None,
        supports_editable_text: false,
        state_flags: if fallback {
            vec!["coregraphics_fallback".into()]
        } else {
            vec![]
        },
        semantic_actions: vec![],
        bounds: Some(desktop_rect(420., 70., 80., 32.)),
        backend_ref: None,
    };
    let mut state = snapshot(Some(capture), vec![element]);
    state.environment.semantic_backend = SemanticBackendKind::MacosAccessibility;
    state.focused_app = Some(
        serde_json::from_value(json!({
            "name":"Fake", "app_id":"fake.app", "pid":42, "window_handle":"fake-window"
        }))
        .unwrap(),
    );
    state
}

fn appshot_request(pid: u32, include_ax_text: bool) -> ServiceRequest {
    ServiceRequest::AppShotCapture {
        request_id: "macos-observe".into(),
        target: Some(WindowTarget {
            window_id: Some(fake_window().window_id),
            pid: Some(pid),
            ..Default::default()
        }),
        frontmost: false,
        flags: AppShotCaptureFlags { include_ax_text },
    }
}

async fn observe(code: &str, fallback: bool, scale: Option<f64>) -> serde_json::Value {
    let dir = unique_temp_dir("macos-observe");
    let source = dir.join("window.png");
    std::fs::write(&source, b"fixture").unwrap();
    let mut state = mac_snapshot(&source, fallback, scale);
    if code == "PermissionRequired" {
        state.environment.semantic_backend = SemanticBackendKind::None;
        state.diagnostics.push(DiagnosticEntry {
            code: "AccessibilityCoverageLimited".into(),
            message: "no AX tree".into(),
            details: None,
        });
    }
    state.diagnostics.push(DiagnosticEntry {
        code: code.into(),
        message: "fixture".into(),
        details: None,
    });
    let daemon = daemon_with(state, success_outcome());
    let response = daemon.handle(appshot_request(42, true)).await;
    let ServiceResponse::AppShotCapture { result } = response else {
        panic!("{response:?}")
    };
    std::fs::remove_file(&result.image.path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let cached = daemon.snapshots.lock().await;
    let shot = result.appshot.as_ref().unwrap();
    let cached = cached.get(&shot.action_snapshot.snapshot_id).unwrap();
    let response = json!(result);
    let shot = &response["appshot"];
    assert_eq!(shot["window_id"], fake_window().window_id);
    assert_eq!(
        shot["semantic_projection"]["elements"],
        json!(cached.elements)
    );
    assert_eq!(
        shot["semantic_projection"]["accessibility"],
        response["ax_status"]
    );
    response
}

#[tokio::test]
async fn macos_observe_projects_shifted_capture_and_keeps_partial_text() {
    let result = observe("AccessibilityTreeTimedOut", false, Some(0.75)).await;
    let shot = &result["appshot"];
    assert_eq!(
        shot["semantic_projection"]["elements"][0]["bounds"],
        json!({
            "space": "stream_pixels", "x": 240.0, "y": 30.0, "width": 60.0, "height": 24.0
        })
    );
    assert_eq!(result["ax_text"], "Known control");
    assert_eq!(result["ax_status"], "available");
    assert_eq!(shot["coverage"]["semantics_complete"], false);
}

#[tokio::test]
async fn macos_observe_cap_without_mapping_keeps_points_and_reports_omission() {
    let result = observe("AccessibilityTreeTruncated", false, None).await;
    let shot = &result["appshot"];
    assert_eq!(
        shot["semantic_projection"]["elements"][0]["bounds"],
        json!(desktop_rect(420., 70., 80., 32.))
    );
    assert_eq!(result["ax_text"], "Known control");
    assert_eq!(shot["coverage"]["semantics_complete"], false);
    assert_eq!(shot["coverage"]["projection_truncated"], false);
}

#[tokio::test]
async fn macos_observe_keeps_browser_controls_when_the_page_is_withheld() {
    for code in [
        "AccessibilityWebContentMissing",
        "AccessibilityWebActionsMissing",
    ] {
        let result = observe(code, false, Some(0.75)).await;
        assert_eq!(result["ax_text"], "Known control");
        assert_eq!(result["ax_status"], "available");
        assert_eq!(result["appshot"]["coverage"]["semantics_complete"], false);
    }
}

#[tokio::test]
async fn macos_observe_fallback_title_is_not_ax_text() {
    for code in [
        "AccessibilityCoverageLimited",
        "AccessibilityUnavailable",
        "PermissionRequired",
    ] {
        let result = observe(code, true, Some(0.75)).await;
        assert!(result.get("ax_text").is_none());
        assert_eq!(result["ax_status"], "unavailable");
        assert_eq!(result["appshot"]["coverage"]["semantics_complete"], false);
    }
}

#[tokio::test]
async fn macos_observe_rejects_mismatched_pid_sibling_and_downgrade() {
    let dir = unique_temp_dir("macos-identity");
    let source = dir.join("window.png");
    std::fs::write(&source, b"fixture").unwrap();
    for (selector, pid, id, scope, moved) in [
        (99, 42, "fake-window", CaptureScope::Window, false),
        (42, 99, "fake-window", CaptureScope::Window, false),
        (42, 42, "sibling", CaptureScope::Window, false),
        (42, 42, "fake-window", CaptureScope::PrimaryDisplay, false),
        (42, 42, "fake-window", CaptureScope::Window, true),
    ] {
        let mut state = mac_snapshot(&source, false, Some(0.75));
        let app = state.focused_app.as_mut().unwrap();
        app.pid = Some(pid);
        app.window_handle = Some(id.into());
        let capture = state.capture.as_mut().unwrap();
        capture.capture_scope = scope;
        if moved {
            capture.source_logical_rect.as_mut().unwrap().x += 10.;
        }
        let daemon = daemon_with(state, success_outcome());
        for include in [true, false] {
            let response = daemon.handle(appshot_request(selector, include)).await;
            if let ServiceResponse::AppShotCapture { result } = &response {
                std::fs::remove_file(&result.image.path).unwrap();
            }
            assert!(matches!(response, ServiceResponse::Error { .. }));
            assert!(daemon.snapshots.lock().await.latest().is_none());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn macos_observe_failed_artifact_preserves_previous_snapshot() {
    let state = mac_snapshot(Path::new("/nonexistent/missing.webp"), false, Some(0.75));
    let daemon = daemon_with(state, success_outcome());
    let mut previous = snapshot(None, Vec::new());
    previous.snapshot_id = "previous".into();
    daemon.snapshots.lock().await.store(previous);
    let response = daemon.handle(appshot_request(42, true)).await;
    assert!(matches!(response, ServiceResponse::Error { .. }));
    assert!(daemon.snapshots.lock().await.is_latest("previous"));
}

#[tokio::test]
async fn macos_observe_private_artifact_and_empty_tree() {
    use std::os::unix::fs::PermissionsExt;
    let dir = unique_temp_dir("macos-private");
    let env = Env::process().with("XDG_RUNTIME_DIR", &dir);
    let sources = sky_cua_platform::capture_artifacts_dir_with_env(&env);
    std::fs::create_dir_all(&sources).unwrap();
    let source = sources.join("window.png");
    std::fs::write(&source, b"fixture").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut state = mac_snapshot(&source, false, Some(0.75));
    state.elements.clear();
    let daemon = daemon_with(state, success_outcome()).with_env(env.clone());
    let ServiceResponse::AppShotCapture { result } = daemon.handle(appshot_request(42, true)).await
    else {
        panic!("missing AppShot");
    };
    assert_eq!(json!(result.ax_status), "empty");
    assert!(result.ax_text.is_none() && !source.exists());
    let cached = daemon.snapshots.lock().await;
    assert_eq!(
        cached
            .latest()
            .unwrap()
            .capture
            .as_ref()
            .unwrap()
            .screenshot_path
            .as_ref(),
        Some(&result.image.path)
    );
    let path = Path::new(&result.image.path);
    assert_eq!(
        path.parent(),
        Some(sky_cua_platform::appshot_artifacts_dir_with_env(&env).as_path())
    );
    for (item, expected) in [(path, 0o600), (path.parent().unwrap(), 0o700)] {
        assert_eq!(
            item.metadata().unwrap().permissions().mode() & 0o777,
            expected
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn macos_observe_restores_visible_overlay_after_error_and_deadline() {
    let dir = unique_temp_dir("guard");
    let host = dir.join("overlay.py");
    crate::overlay::test_support::write_fake_overlay_host(&host);
    let daemon = daemon_with_backend_and_overlay(
        Box::new(HangingBackend::default()),
        start_arrival_test_overlay(host, dir.join("overlay.sock")),
    )
    .with_env(Env::process().with(DEADLINE_ENV, "50"));
    daemon.overlay.lock().await.set_state(AgentCursorState {
        window_handle: None,
        visible: true,
        sequence: 0,
        model_point: None,
        native_point: None,
        snapshot_id: None,
        source_action: None,
        updated_at_ms: 0,
    });
    let requests = [
        (
            appshot_request(42, true),
            BackendErrorCode::ActionUnsupportedForEnvironment,
        ),
        (
            ServiceRequest::AppShotCapture {
                request_id: "timeout".into(),
                target: None,
                frontmost: true,
                flags: AppShotCaptureFlags {
                    include_ax_text: true,
                },
            },
            BackendErrorCode::DesktopRequestDeadlineExceeded,
        ),
    ];
    for (request, expected) in requests {
        let response = daemon.handle(request).await;
        assert!(
            matches!(response, ServiceResponse::Error { ref code, .. } if code == expected.as_str()),
            "{response:?}"
        );
        assert!(daemon.overlay.lock().await.state().unwrap().visible);
    }
    let log = std::fs::read_to_string(dir.join("overlay.sock.requests")).unwrap();
    assert_eq!(log.matches("hide\nshow\n").count(), 2, "{log}");
    drop(daemon);
    std::fs::remove_dir_all(dir).unwrap();
}
