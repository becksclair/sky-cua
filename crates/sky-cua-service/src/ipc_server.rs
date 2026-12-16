use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use sky_cua_platform::model::{CuaCancellation, ServiceRequest, ServiceResponse};
#[cfg(windows)]
use sky_cua_platform::service_tcp_addr;
#[cfg(unix)]
use sky_cua_platform::{SERVICE_SOCKET_PATH_ENV, service_socket_path};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
#[cfg(windows)]
use tokio::net::{TcpListener, TcpStream};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tracing::{info, warn};

#[cfg(unix)]
use crate::codex_browser_compat::{
    CodexBrowserBackend, CodexBrowserCompatListener, accept_configured as accept_codex_browser,
};
use crate::daemon::ServiceDaemon;

pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Pause after a failed accept. Errors like EMFILE leave the connection queued,
/// so retrying immediately spins the loop and floods the log.
pub(crate) const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(5);

/// Housekeeping cadence (socket re-bind, idle exit). A fixed interval rather
/// than a per-iteration sleep, so a steady stream of accepts or accept errors
/// cannot keep resetting it and starve the housekeeping arm.
fn maintenance_interval() -> tokio::time::Interval {
    maintenance_interval_every(MAINTENANCE_INTERVAL)
}

fn maintenance_interval_every(period: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

/// Cap on a single IPC line (request or response). Screenshots travel
/// base64-inline in responses; requests are small. 64MiB is generous
/// headroom while still bounding memory against a wedged/malicious peer.
const MAX_IPC_LINE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct ConnectionTracker {
    active_connections: tokio::sync::Mutex<usize>,
}

impl ConnectionTracker {
    async fn register(&self) {
        let mut active_connections = self.active_connections.lock().await;
        *active_connections += 1;
    }

    async fn unregister(&self) {
        // Overlay expiry belongs to the daemon's bounded idle watchdog. Never
        // perform overlay host I/O from connection teardown: doing so either
        // races a replacement client or makes registration depend on cleanup.
        let mut active_connections = self.active_connections.lock().await;
        *active_connections = active_connections.saturating_sub(1);
    }

    async fn is_idle(&self) -> bool {
        *self.active_connections.lock().await == 0
    }
}

#[cfg(unix)]
pub async fn run_service() -> Result<()> {
    let socket_path = service_socket_path();
    let socket_path_overridden = std::env::var_os(SERVICE_SOCKET_PATH_ENV).is_some();
    if let Some(parent) = socket_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
        if !socket_path_overridden {
            set_owner_only_permissions(parent)?;
        }
    }

    // Singleton guard: only the flock holder may unlink and bind the socket
    // path. Without it, concurrent spawns stomp a healthy daemon's socket and
    // an orphaned daemon's shutdown deletes the current owner's socket file,
    // leaving windows where new clients fail to connect and hosts lose the
    // whole tool surface for a turn.
    let singleton_lock = match acquire_singleton_lock(&socket_path)? {
        Some(lock) => lock,
        None => {
            info!(
                "another sky-cua-service instance owns {}; exiting so clients use it",
                socket_path.display()
            );
            return Ok(());
        }
    };

    if socket_path.exists() {
        let _ = tokio::fs::remove_file(&socket_path).await;
    }

    let mut listener = UnixListener::bind(&socket_path)?;
    // The socket peer is the authorization boundary for privileged requests
    // (session presence can unlock the desktop), so restrict the inode itself
    // even when the path override or temp-dir fallback skips the parent
    // tightening above.
    set_socket_owner_only_permissions(&socket_path)?;
    let daemon = Arc::new(ServiceDaemon::new(socket_path.clone()).await?);
    let _health_capability_refresher = daemon.spawn_health_capability_refresher();
    let _overlay_watchdog = daemon.spawn_overlay_idle_watchdog();
    let _session_presence_watchdog = daemon.spawn_session_presence_watchdog();
    let _scrcpy_liveness_watchdog = daemon.spawn_scrcpy_liveness_watchdog();
    let _phone_overlay_idle_watchdog = daemon.spawn_phone_overlay_idle_watchdog();
    let _fd_census = crate::fd_budget::spawn_fd_census();
    let connections = Arc::new(ConnectionTracker::default());
    let codex_backend: Arc<dyn CodexBrowserBackend> = daemon.codex_browser_backend();
    // A JS socket failure must not disable desktop or direct MCP operations.
    let mut codex_browser = if daemon.effective_browser_control_mode().is_ok() {
        CodexBrowserCompatListener::bind_configured(&socket_path).unwrap_or_else(|error| {
            daemon.record_browser_control_startup_diagnostic(
                sky_cua_platform::model::DiagnosticEntry {
                    code: "CodexBrowserIngressUnavailable".to_owned(),
                    message:
                        "Browse JS socket unavailable. Check codex_socket_path and restart Sky."
                            .to_owned(),
                    details: Some(error.to_string()),
                },
            );
            warn!("failed to bind Browse JS socket: {error:#}");
            None
        })
    } else {
        None
    };
    if let Some(listener) = &codex_browser {
        info!(
            "Codex browser compatibility ingress listening on {}",
            listener.path().display()
        );
    }
    info!("sky-cua-service listening on {}", socket_path.display());

    // Keep the receiver even when an accept wins the same select as SIGTERM.
    // A new subscription would miss the signal already sent to this one.
    let mut shutdown = std::pin::pin!(shutdown_signal());
    let mut maintenance = maintenance_interval();
    loop {
        tokio::select! {
            accept_result = listener.accept() => {
                match accept_result {
                    Ok((stream, _)) => {
                        spawn_connection_handler(stream, &daemon, &connections).await;
                    }
                    Err(error) => {
                        warn!("sky-cua IPC accept error: {error}");
                        tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    }
                }
            }
            accept_result = accept_codex_browser(codex_browser.as_ref()) => {
                match accept_result {
                    Ok(stream) => {
                        spawn_codex_browser_handler(
                            stream,
                            &connections,
                            &codex_backend,
                        ).await;
                    }
                    Err(error) => {
                        warn!("Codex browser compatibility accept error: {error}");
                        tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    }
                }
            }
            _ = maintenance.tick() => {
                // Recreate the socket path if something unlinked it (a stale
                // pre-singleton daemon's shutdown, runtime-dir cleanup). The
                // existing listener keeps serving connected clients, but new
                // clients get ENOENT until the path exists again; holding the
                // singleton lock makes re-binding safe.
                if !socket_path.exists() {
                    match UnixListener::bind(&socket_path) {
                        Ok(replacement) => {
                            if let Err(error) = set_socket_owner_only_permissions(&socket_path) {
                                warn!(
                                    "failed to restrict re-bound socket permissions at {}: {error}",
                                    socket_path.display()
                                );
                            }
                            let displaced = std::mem::replace(&mut listener, replacement);
                            // Clients that completed connect(2) against the
                            // unlinked inode are still queued on the old
                            // listener; serve them instead of dropping them.
                            let drained =
                                drain_pending_connections(&displaced, &daemon, &connections).await;
                            warn!(
                                "sky-cua-service socket file disappeared at {}; re-bound the listener (served {drained} queued connection(s))",
                                socket_path.display()
                            );
                        }
                        Err(error) => {
                            warn!(
                                "sky-cua-service socket file disappeared at {} and re-binding failed: {error}; new clients will fail to connect until the daemon restarts",
                                socket_path.display()
                            );
                        }
                    }
                }

                if let Some(listener) = codex_browser.as_mut() {
                    match listener.rebind_if_unlinked() {
                        Ok(true) => warn!(
                            "Codex browser compatibility socket disappeared at {}; re-bound the listener",
                            listener.path().display()
                        ),
                        Ok(false) => {}
                        Err(error) => warn!(
                            "Codex browser compatibility socket disappeared and re-binding failed: {error:#}"
                        ),
                    }
                }

                if service_idle_timed_out(&daemon, &connections).await {
                    info!("sky-cua-service idle timeout reached; exiting");
                    break;
                }
            }
            _ = &mut shutdown => {
                info!("sky-cua-service shutdown signal received; exiting");
                break;
            }
        }
    }

    daemon.shutdown_phone_direct().await;

    // Unload this process's persistent KWin focus watcher so it does not
    // keep firing callbacks at a dead bus name after the daemon exits.
    #[cfg(target_os = "linux")]
    sky_cua_linux::kwin_script::shutdown().await;

    // Holding the singleton lock proves this daemon still owns the socket
    // path, so removing it here cannot delete a successor's socket.
    let _ = tokio::fs::remove_file(&socket_path).await;
    if let Some(listener) = &codex_browser {
        listener.remove_socket().await;
    }
    drop(singleton_lock);
    Ok(())
}

#[cfg(unix)]
async fn spawn_codex_browser_handler(
    stream: UnixStream,
    connections: &Arc<ConnectionTracker>,
    backend: &Arc<dyn CodexBrowserBackend>,
) {
    let connections = connections.clone();
    let backend = backend.clone();
    connections.register().await;
    tokio::spawn(async move {
        if let Err(error) = crate::codex_browser_compat::serve_connection(stream, backend).await {
            warn!("Codex browser compatibility connection error: {error:#}");
        }
        connections.unregister().await;
    });
}

#[cfg(unix)]
async fn spawn_connection_handler(
    stream: UnixStream,
    daemon: &Arc<ServiceDaemon>,
    connections: &Arc<ConnectionTracker>,
) {
    let daemon = daemon.clone();
    connections.register().await;
    let connections = connections.clone();
    tokio::spawn(async move {
        if let Err(error) = handle_connection(stream, daemon.clone()).await {
            warn!("sky-cua IPC connection error: {error}");
        }
        connections.unregister().await;
    });
}

/// Serve connections already queued on a displaced listener without waiting
/// for new ones. Bounded so a connect flood cannot pin the select loop.
#[cfg(unix)]
async fn drain_pending_connections(
    listener: &UnixListener,
    daemon: &Arc<ServiceDaemon>,
    connections: &Arc<ConnectionTracker>,
) -> usize {
    const MAX_DRAINED_CONNECTIONS: usize = 32;
    let mut drained = 0;
    while drained < MAX_DRAINED_CONNECTIONS {
        match tokio::time::timeout(Duration::ZERO, listener.accept()).await {
            Ok(Ok((stream, _))) => {
                spawn_connection_handler(stream, daemon, connections).await;
                drained += 1;
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    drained
}

/// Try to take the exclusive daemon lock next to the socket path.
///
/// Returns `Ok(None)` when another live daemon holds the lock. The lock file
/// is intentionally never removed: unlinking it would let a third daemon
/// acquire a fresh lock on the recreated path while the old lock holder still
/// runs, which is the stomping bug this guard exists to prevent.
#[cfg(unix)]
pub(crate) fn acquire_singleton_lock(
    socket_path: &std::path::Path,
) -> Result<Option<std::fs::File>> {
    use std::io::Write;
    use std::os::unix::io::AsRawFd;

    let mut lock_name = socket_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("service.sock"));
    lock_name.push(".lock");
    let lock_path = socket_path.with_file_name(lock_name);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    match nonblocking_flock_outcome(|| {
        let result = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })? {
        FlockOutcome::Acquired => {
            lock_file.set_len(0)?;
            (&lock_file).write_all(std::process::id().to_string().as_bytes())?;
            Ok(Some(lock_file))
        }
        FlockOutcome::Held => Ok(None),
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum FlockOutcome {
    Acquired,
    Held,
}

/// Drive a non-blocking flock attempt to a terminal outcome, retrying EINTR:
/// a signal can interrupt even `LOCK_NB`, and that must not abort daemon
/// startup.
#[cfg(unix)]
fn nonblocking_flock_outcome(
    mut attempt: impl FnMut() -> std::io::Result<()>,
) -> Result<FlockOutcome> {
    loop {
        match attempt() {
            Ok(()) => return Ok(FlockOutcome::Acquired),
            Err(error) => match error.raw_os_error() {
                Some(libc::EWOULDBLOCK) => return Ok(FlockOutcome::Held),
                Some(libc::EINTR) => continue,
                _ => return Err(error.into()),
            },
        }
    }
}

#[cfg(unix)]
fn shutdown_signal() -> impl Future<Output = ()> {
    use tokio::signal::unix::{SignalKind, signal};

    let receiver = signal(SignalKind::terminate());
    async move {
        match receiver {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                warn!("failed to install SIGTERM handler: {error}");
                std::future::pending::<()>().await;
            }
        }
    }
}

#[cfg(windows)]
pub async fn run_service() -> Result<()> {
    let bind_addr = service_tcp_addr();
    let listener = TcpListener::bind(&bind_addr).await?;
    let local_addr = listener.local_addr()?.to_string();
    let daemon = Arc::new(ServiceDaemon::new(local_addr.clone().into()).await?);
    let _health_capability_refresher = daemon.spawn_health_capability_refresher();
    let _overlay_watchdog = daemon.spawn_overlay_idle_watchdog();
    let _session_presence_watchdog = daemon.spawn_session_presence_watchdog();
    let _scrcpy_liveness_watchdog = daemon.spawn_scrcpy_liveness_watchdog();
    let _phone_overlay_idle_watchdog = daemon.spawn_phone_overlay_idle_watchdog();
    let connections = Arc::new(ConnectionTracker::default());
    info!("sky-cua-service listening on {}", local_addr);

    let mut maintenance = maintenance_interval();
    loop {
        tokio::select! {
            accept_result = listener.accept() => {
                match accept_result {
                    Ok((stream, _)) => {
                        let daemon = daemon.clone();
                        connections.register().await;
                        let connections = connections.clone();
                        tokio::spawn(async move {
                            if let Err(error) = handle_connection(stream, daemon.clone()).await {
                                warn!("sky-cua IPC connection error: {error}");
                            }
                            connections.unregister().await;
                        });
                    }
                    Err(error) => {
                        warn!("sky-cua IPC accept error: {error}");
                        tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    }
                }
            }
            _ = maintenance.tick() => {
                if service_idle_timed_out(&daemon, &connections).await {
                    info!("sky-cua-service idle timeout reached; exiting");
                    break;
                }
            }
        }
    }

    Ok(())
}

async fn service_idle_timed_out(daemon: &ServiceDaemon, connections: &ConnectionTracker) -> bool {
    daemon_idle_timed_out(daemon, connections).await
        // Keep recent Browse leases alive between requests.
        && !crate::browser::browser_session_lingering()
}

/// Leaves out Browse leases, which the whole process shares.
pub(crate) async fn daemon_idle_timed_out(
    daemon: &ServiceDaemon,
    connections: &ConnectionTracker,
) -> bool {
    connections.is_idle().await
        && daemon.idle_for().await >= IDLE_TIMEOUT
        // Companion Direct is a persistent inbound listener. Once explicitly
        // enabled it must remain available for a phone to reconnect even when
        // no MCP client is currently connected.
        && !daemon.phone_direct_listener_active().await
        // An operator session can outlive its connection while it drains.
        && !daemon.has_operator()
}

#[cfg(test)]
fn idle_timed_out(
    idle_for: Duration,
    active_connections: usize,
    direct_listener_active: bool,
) -> bool {
    active_connections == 0 && idle_for >= IDLE_TIMEOUT && !direct_listener_active
}

#[cfg(unix)]
fn set_owner_only_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(unix)]
fn set_socket_owner_only_permissions(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(unix)]
async fn handle_connection(stream: UnixStream, daemon: Arc<ServiceDaemon>) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use sky_cua_platform::process::darwin::{local_peer_pid, process_generation};
        let caller = local_peer_pid(&stream)
            .and_then(process_generation)
            .map(|p| (p.pid, p.started_at_micros));
        crate::snapshot_manager::DRAG_CALLER
            .scope(caller, Box::pin(handle_stream(stream, daemon)))
            .await
    }
    #[cfg(not(target_os = "macos"))]
    handle_stream(stream, daemon).await
}

#[cfg(windows)]
async fn handle_connection(stream: TcpStream, daemon: Arc<ServiceDaemon>) -> Result<()> {
    handle_stream(stream, daemon).await
}

pub(crate) async fn handle_stream<S>(stream: S, daemon: Arc<ServiceDaemon>) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    loop {
        let mut line = String::new();
        let read = {
            let mut limited = (&mut reader).take(MAX_IPC_LINE_BYTES);
            limited.read_line(&mut line).await?
        };
        if read == 0 {
            return Ok(());
        }
        if read as u64 == MAX_IPC_LINE_BYTES && !line.ends_with('\n') {
            // The stream is unsynchronized past this point (we stopped mid
            // frame, not at a line boundary), so closing the connection here
            // is correct, unlike the malformed-JSON case below.
            let response = oversized_request_response();
            write_response(&mut writer, &response).await?;
            return Ok(());
        }
        let response = match serde_json::from_str::<ServiceRequest>(line.trim_end()) {
            Ok(
                request @ (ServiceRequest::McpAction { .. } | ServiceRequest::MacSequence { .. }),
            ) => {
                // MCP and sequence sockets opt in to cancellation by half-close.
                // Its socket belongs to exactly one call, so client death and
                // explicit cancellation cannot reach a later request.
                let peer = CuaCancellation::new();
                let work = daemon.handle_with_peer(request, Some(peer.clone()));
                tokio::pin!(work);
                let response = tokio::select! {
                    biased;
                    _ = reader.fill_buf() => {
                        peer.cancel();
                        work.await
                    }
                    response = &mut work => response,
                };
                return write_response(&mut writer, &response).await;
            }
            Ok(
                request @ (ServiceRequest::MacAction { .. } | ServiceRequest::MacAppShot { .. }),
            ) => {
                // MCP drag_between and checked presses use a dedicated
                // socket. A half-close still expects a final outcome there.
                let can_read_outcome = matches!(
                    &request,
                    ServiceRequest::MacAction {
                        effect: Some(_),
                        ..
                    } | ServiceRequest::MacAction {
                        operation: sky_cua_platform::model::MacOperation::DragBetween { .. },
                        ..
                    }
                );
                // A cancelled REPL cell terminates its kernel. Watch the socket
                // even while the turn is waiting for the desktop. Scope the
                // token to this dispatch, never to a possibly reused turn ID.
                let peer = CuaCancellation::new();
                let work = daemon.handle_with_peer(request, Some(peer.clone()));
                tokio::pin!(work);
                tokio::select! {
                    biased;
                    next = reader.fill_buf() => {
                        // The JS transport sends one request at a time. Leave
                        // any pipelined frame buffered for the next iteration.
                        if !matches!(next, Ok(bytes) if !bytes.is_empty()) {
                            peer.cancel();
                            // Retain the lane until native release/overlay cleanup.
                            let response = work.await;
                            next?;
                            if can_read_outcome {
                                write_response(&mut writer, &response).await?;
                            }
                            return Ok(());
                        }
                        work.await
                    }
                    response = &mut work => response,
                }
            }
            Ok(request) => daemon.handle(request).await,
            Err(error) => malformed_request_response(&error),
        };
        write_response(&mut writer, &response).await?;
    }
}

async fn write_response<W>(writer: &mut W, response: &ServiceResponse) -> Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let encoded = serde_json::to_vec(response)?;
    writer.write_all(&encoded).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

fn malformed_request_response(error: &serde_json::Error) -> ServiceResponse {
    ServiceResponse::Error {
        ok: false,
        code: "SKY_CUA_INVALID_REQUEST".to_string(),
        message: format!("failed to parse sky-cua IPC request as JSON: {error}"),
        session_id: None,
        turn_id: None,
        retry: None,
    }
}

fn oversized_request_response() -> ServiceResponse {
    ServiceResponse::Error {
        ok: false,
        code: "SKY_CUA_FRAME_TOO_LARGE".to_string(),
        message: format!(
            "sky-cua IPC request line exceeded {MAX_IPC_LINE_BYTES} bytes without a newline"
        ),
        session_id: None,
        turn_id: None,
        retry: None,
    }
}

#[cfg(test)]
mod tests;
