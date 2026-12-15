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
async fn mcp_cancellation_withdraws_only_the_queued_request_and_drains_cleanup() {
    let backend = BlockingBackend::new(snapshot(Some(capture_with_rect()), vec![]));
    let daemon = Arc::new(daemon_with_backend(Box::new(backend.clone())));
    let request = Box::new(
        authorized_action_request(&daemon, ActionName::Click, json!({"x": 1.0, "y": 2.0})).await,
    );
    let frame = ServiceRequest::McpAction {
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
