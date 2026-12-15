use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

async fn send(daemon: &Arc<ServiceDaemon>, frame: ServiceRequest) -> DuplexStream {
    let (mut client, server) = tokio::io::duplex(8192);
    tokio::spawn(crate::ipc_server::handle_stream(server, daemon.clone()));
    let mut payload = serde_json::to_vec(&frame).unwrap();
    payload.push(b'\n');
    client.write_all(&payload).await.unwrap();
    client
}

async fn reply(client: DuplexStream) -> ServiceResponse {
    let mut line = String::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        BufReader::new(client).read_line(&mut line),
    )
    .await
    .expect("cancellation must not wait for the desktop lane")
    .unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn background_only_refusals_do_not_prepare_the_overlay_or_call_the_backend() {
    let backend = BlockingBackend::new(snapshot(Some(capture_with_rect()), vec![]));
    let daemon = Arc::new(daemon_with_backend(Box::new(backend.clone())));
    let request =
        authorized_action_request(&daemon, ActionName::Click, json!({"x":1.0,"y":2.0})).await;
    let mut stale = request.clone();
    stale.appshot_id = Some("expired".into());
    let _locked = daemon.overlay.lock().await;
    for (frame, expected) in [
        (
            ServiceRequest::ActivateWindow {
                target: WindowTarget {
                    window_id: Some("34".into()),
                    ..Default::default()
                },
                context: None,
                background_only: true,
            },
            "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
        ),
        (
            ServiceRequest::McpAction {
                request: Box::new(stale),
                background_only: true,
            },
            "SnapshotStale",
        ),
        (
            ServiceRequest::McpAction {
                request: Box::new(request),
                background_only: true,
            },
            "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
        ),
    ] {
        let response = reply(send(&daemon, frame).await).await;
        assert!(
            matches!(&response, ServiceResponse::Error {code, ..} if code == expected),
            "{response:?}"
        );
        assert_eq!(backend.execute_calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn mcp_cancellation_withdraws_only_the_queued_request_and_drains_cleanup() {
    let backend = BlockingBackend::new(snapshot(Some(capture_with_rect()), vec![]));
    let daemon = Arc::new(daemon_with_backend(Box::new(backend.clone())));
    let request = Box::new(
        authorized_action_request(&daemon, ActionName::Click, json!({"x": 1.0, "y": 2.0})).await,
    );
    let frame = ServiceRequest::McpAction {
        background_only: false,
        request: request.clone(),
    };
    assert!(!frame.is_idempotent());
    let mut active = send(&daemon, frame.clone()).await;
    tokio::time::timeout(
        Duration::from_secs(2),
        backend.first_execute_started.notified(),
    )
    .await
    .unwrap();

    let mut queued = send(&daemon, frame).await;
    tokio::task::yield_now().await;
    queued.shutdown().await.unwrap();
    assert!(
        matches!(reply(queued).await, ServiceResponse::Error { code, .. } if code == "Cancelled")
    );
    assert_eq!(backend.execute_calls.load(Ordering::SeqCst), 1);

    // Keep the overlay locked across native release. No following action
    // may enter until failure feedback has been cleared as well.
    let overlay = daemon.overlay.lock().await;
    active.shutdown().await.unwrap();
    tokio::task::yield_now().await;
    assert!(daemon.desktop_lane.try_lock().is_err());
    backend.release_first_execute.notify_one();
    tokio::task::yield_now().await;
    assert!(daemon.desktop_lane.try_lock().is_err());
    drop(overlay);
    assert!(
        matches!(reply(active).await, ServiceResponse::ExecuteAction { outcome } if outcome.code == "CuaActionOutcomeUnknown")
    );
    assert!(!daemon.overlay.lock().await.state().unwrap().visible);

    // An ordinary caller can still end its request input and read a reply.
    let mut fresh = send(&daemon, ServiceRequest::ExecuteAction { request }).await;
    fresh.shutdown().await.unwrap();
    assert!(
        matches!(reply(fresh).await, ServiceResponse::ExecuteAction { outcome } if outcome.success)
    );
    assert_eq!(backend.execute_calls.load(Ordering::SeqCst), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn mac_actions_never_wait_for_overlay_capacity_or_feedback() {
    let backend = ArrivalCheckingBackend {
        mac: true,
        snapshot: snapshot(None, Vec::new()),
        arrival_marker: PathBuf::new(),
        dispatched_after_arrival: Arc::default(),
    };
    let daemon = daemon_with_backend(Box::new(backend));
    let mut click =
        authorized_action_request(&daemon, ActionName::Click, json!({"x": 42.0, "y": 24.0})).await;
    let locked = daemon.overlay.lock().await;
    let mut hide = std::pin::pin!(daemon.handle(ServiceRequest::HideAgentCursor { reason: None }));
    tokio::select! {
        biased;
        _ = &mut hide => panic!("hide must acknowledge the renderer"),
        () = tokio::task::yield_now() => {}
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        for x in 1..=64 {
            click.arguments["x"] = x.into();
            let response = daemon
                .handle(ServiceRequest::ExecuteAction {
                    request: Box::new(click.clone()),
                })
                .await;
            assert!(
                matches!(response, ServiceResponse::ExecuteAction { outcome } if outcome.success)
            );
        }
    })
    .await
    .expect("native input and its reply must beat renderer release");
    drop(locked);
    assert!(matches!(
        hide.await,
        ServiceResponse::HideAgentCursor { .. }
    ));
    let status = daemon.handle(ServiceRequest::AgentCursorStatus).await;
    let ServiceResponse::AgentCursorStatus {
        state: Some(state),
        diagnostics,
        ..
    } = status
    else {
        panic!("{status:?}")
    };
    assert!(state.visible, "an older hide must not overtake input");
    assert_eq!(state.native_point.or(state.model_point).unwrap().x, 64.0);
    assert!(
        diagnostics
            .iter()
            .any(|entry| entry.code == "AgentCursorUpdatesDropped")
    );
}
