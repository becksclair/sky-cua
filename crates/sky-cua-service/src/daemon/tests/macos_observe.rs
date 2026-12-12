use super::*;
use sky_cua_macos::coords::desktop_rect;

async fn observe(code: &str, fallback: bool, scale: Option<f64>) -> serde_json::Value {
    let dir = unique_temp_dir("macos-observe");
    let source = dir.join("window.png");
    std::fs::write(&source, b"fixture").unwrap();
    let mut capture = capture_with_path(&source);
    capture.backend = CaptureBackendKind::ScreenCaptureKit;
    capture.capture_scope = CaptureScope::Window;
    // The parent ends at x=400. Its popover extends into a shifted capture.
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
    state.diagnostics.push(DiagnosticEntry {
        code: code.into(),
        message: "fixture".into(),
        details: None,
    });
    let daemon = daemon_with(state, success_outcome());
    let response = daemon
        .handle(ServiceRequest::AppShotCapture {
            request_id: "macos-observe".into(),
            target: Some(WindowTarget {
                window_id: Some(fake_window().window_id),
                ..Default::default()
            }),
            frontmost: false,
            flags: AppShotCaptureFlags {
                include_ax_text: true,
            },
        })
        .await;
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
async fn macos_observe_fallback_title_is_not_ax_text() {
    for code in ["AccessibilityCoverageLimited", "AccessibilityUnavailable"] {
        let result = observe(code, true, Some(0.75)).await;
        assert!(result.get("ax_text").is_none());
        assert_eq!(result["ax_status"], "unavailable");
        assert_eq!(result["appshot"]["coverage"]["semantics_complete"], false);
    }
}
