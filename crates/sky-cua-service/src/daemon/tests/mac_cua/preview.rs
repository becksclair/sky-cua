//! Real stream and AX reference, with a separate no-input ledger for
//! service-side AppShot and consecutive drag authorization.
use super::*;
use sky_cua_macos::{MacosDesktopBackend, preview::Scope};
use sky_cua_platform::process::darwin::process_generation;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Sky Box preview fixture only"]
async fn live_preview_authority() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    crate::snapshot_manager::DRAG_CALLER
        .scope(Some((15, 1)), Box::pin(hold_observations()))
        .await;
}

async fn hold_observations() {
    let backend = MacosDesktopBackend::new();
    let pid = std::env::var("PREVIEW_PID").unwrap().parse().unwrap();
    let window_id = std::env::var("PREVIEW_WINDOW")
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let target = backend
        .resolve_window_target(&WindowTarget {
            pid: Some(pid),
            window_id: Some(window_id.to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(target.title.as_deref(), Some("Exclusion stage"));
    let state = backend
        .get_app_state_for_window(&target, CaptureScreenMode::Never)
        .await
        .unwrap();
    let anchor = state
        .elements
        .iter()
        .find(|e| e.name.as_deref() == Some("Anchor"))
        .unwrap();
    assert!(anchor.backend_ref.is_some());
    let press = ActionRequest {
        action: ActionName::ActivateElement,
        snapshot_id: Some(state.snapshot_id),
        resolved_focused_app: state.focused_app,
        element_index: Some(anchor.element_index),
        resolved_element: Some(anchor.clone()),
        arguments: json!({}),
        appshot_id: None,
        resolved_target_element: None,
        resolved_capture: None,
        environment: None,
    };
    let ledger = WindowBackend::new();
    let single = daemon_with_backend(Box::new(ledger.clone()));
    let drag = daemon_with_backend(Box::new(ledger.clone()));
    let action = observe(&single).await;
    let endpoints = pair(&drag, "ours").await;
    let scope = Scope {
        owner: process_generation(pid).unwrap(),
        window_id,
        bounds: target.bounds.clone().unwrap(),
    };
    let mut preview = backend
        .start_preview(scope.clone(), CuaCancellation::new())
        .await
        .unwrap();
    let start = std::time::Instant::now();
    let mut delivered = 0;
    while preview.counts().0 < 2000 {
        assert!(
            start.elapsed() < Duration::from_secs(155),
            "{:?}",
            preview.counts()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        match preview.read(|info, _| assert_eq!(info.scope, scope)).await {
            Ok(()) => delivered += 1,
            Err(status) => assert!(!status.terminal(), "stream {status:?}"),
        }
    }
    let (frames, drops) = preview.counts();
    assert!(
        drops > 1000 && delivered > 100,
        "frames={frames} drops={drops} delivered={delivered}"
    );
    assert_eq!(ledger.writes.load(Ordering::SeqCst), 0);
    stage("busy").await;
    let wait = std::time::Instant::now();
    require_read(&mut preview, &scope).await;
    assert!(wait.elapsed() >= Duration::from_millis(500));
    backend.execute_action(press.clone()).await.unwrap();
    require_read(&mut preview, &scope).await;
    let fresh = backend
        .get_app_state_for_window(&target, CaptureScreenMode::Never)
        .await
        .unwrap();
    assert!(
        fresh
            .elements
            .iter()
            .any(|e| e.name.as_deref() == Some("Anchor") && e.backend_ref.is_some())
    );
    eprintln!("retained press, preview read and fresh AX observation after busy app");
    assert!(matches!(
        single.handle(request(&action)).await,
        ServiceResponse::MacAction { .. }
    ));
    assert!(matches!(
        drag.handle(request(&endpoints)).await,
        ServiceResponse::MacAction { .. }
    ));
    refusal(drag.handle(request(&endpoints)).await, "SnapshotStale");
    observe(&single).await;
    refusal(single.handle(request(&action)).await, "SnapshotStale");
    assert_eq!(ledger.writes.load(Ordering::SeqCst), 2);

    stage("withdraw").await;
    assert!(
        preview
            .read(|_, _| panic!("late delivery"))
            .await
            .unwrap_err()
            .terminal()
    );
    assert_eq!(
        backend.execute_action(press).await.unwrap_err().code,
        "SnapshotStale"
    );
    eprintln!(
        "frames={frames} drops={drops} delivered={delivered} active_writes=1 drag_writes=1 stale_after_withdrawal=true"
    );
    std::fs::remove_dir_all(ledger.dir).unwrap();
}

async fn stage(operation: &str) {
    let command = PathBuf::from(std::env::var("PREVIEW_WITHDRAW").unwrap());
    std::fs::write(&command, operation).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while command.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

async fn require_read(preview: &mut sky_cua_macos::preview::Preview, scope: &Scope) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match preview.read(|info, _| assert_eq!(&info.scope, scope)).await {
                Ok(()) => break,
                Err(status) if status.terminal() => panic!("read failed {status:?}"),
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
}
