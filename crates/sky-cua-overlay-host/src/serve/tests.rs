//! Transport tests for the serve loops, pinned to the no-op backend.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use sky_cua_overlay_host::{
    OVERLAY_HOST_PROTOCOL_VERSION, OverlayHostMessage, OverlayHostMessageKind, OverlayHostReply,
};
use sky_cua_platform::Env;
use sky_cua_platform::config::OVERLAY_BACKEND_ENV;
use sky_cua_platform::model::{AgentCursorPoint, AgentCursorState, CoordinateSpace};

use super::{CLIENT_IO_TIMEOUT, ParentWatch, serve_tcp, serve_unix_socket, serve_unix_socket_with};

#[test]
fn parent_watch_reports_an_orphan_only_when_the_parent_process_changed() {
    let watch = ParentWatch::new();
    assert!(!watch.orphaned());
    // A host started by a process that has since exited sees a different
    // parent (the init process) than the one it recorded.
    let started_by_another_process = ParentWatch {
        parent: watch.parent.wrapping_add(1),
    };
    assert!(started_by_another_process.orphaned());
}

/// Pin the serve loops to the noop backend: these are transport tests and
/// must never attach to a live desktop backend (the auto-selected KWin
/// effect on a Plasma host with the sky-cua effect installed, for
/// example).
fn noop_backend() -> Env {
    Env::process().with(OVERLAY_BACKEND_ENV, "noop")
}

#[test]
fn unix_socket_serve_keeps_overlay_visible_until_service_hides_it() {
    let server = SocketServer::start("socket-no-idle-hide", serve_unix_socket_with);

    let set = server.send(set_cursor());
    assert!(set.state.as_ref().expect("state").visible);

    // The overlay host is no longer an independent lifecycle owner. It
    // keeps the surface visible until the service's idle/session cleanup
    // sends an explicit hide.
    thread::sleep(Duration::from_millis(200));

    let probe = server.send(request(OverlayHostMessageKind::Capabilities));
    assert!(
        probe.state.as_ref().expect("state").visible,
        "overlay host should not auto-hide without a service hide request"
    );

    server.stop();
}

#[test]
fn unix_socket_serve_round_trips_json_lines() {
    let server = SocketServer::start("socket-serve", serve_unix_socket);

    let set = server.send(set_cursor());
    assert!(set.ok);
    assert!(set.state.as_ref().expect("state").visible);

    let hidden = server.send(OverlayHostMessage {
        reason: Some("capture".to_string()),
        ..request(OverlayHostMessageKind::Hide)
    });
    assert!(!hidden.state.as_ref().expect("state").visible);
    assert!(
        hidden
            .diagnostics
            .iter()
            .any(|entry| entry.code == "OverlayCursorHidden")
    );

    let path = server.path.clone();
    server.stop();
    assert!(!path.exists());
}

#[test]
fn tcp_serve_round_trips_json_lines() {
    let server = TcpServer::start();

    let set = server.send(set_cursor());
    assert!(set.ok);
    assert!(set.state.as_ref().expect("state").visible);

    server.stop();
}

/// The service's readiness probe connects and disconnects at once. Darwin
/// then rejects the timeout setup on the accepted stream with `EINVAL`,
/// which must cost that one connection, never the host.
#[test]
fn unix_socket_serve_survives_a_client_that_disconnects_before_setup() {
    let server = SocketServer::start("socket-probe", serve_unix_socket);

    drop(UnixStream::connect(&server.path).expect("connect readiness probe"));
    // Let the host accept the already-closed connection.
    thread::sleep(Duration::from_millis(80));

    server.stop();
}

#[test]
fn unix_socket_serve_drops_idle_client_and_serves_next_request() {
    let server = SocketServer::start("socket-idle-client", serve_unix_socket);

    let idle = UnixStream::connect(&server.path).expect("connect idle socket client");
    thread::sleep(CLIENT_IO_TIMEOUT + Duration::from_millis(50));

    let set = server.send(set_cursor());
    assert!(set.ok);
    drop(idle);

    server.stop();
}

#[test]
fn tcp_serve_drops_idle_client_and_serves_next_request() {
    let server = TcpServer::start();

    let idle = TcpStream::connect(&server.addr).expect("connect idle client");
    thread::sleep(CLIENT_IO_TIMEOUT + Duration::from_millis(50));

    let set = server.send(set_cursor());
    assert!(set.ok);
    drop(idle);

    server.stop();
}

#[test]
fn unix_socket_serve_round_trips_guidance_marks_and_isolation() {
    use sky_cua_platform::model::{
        GuidanceAnchor, GuidanceAuthority, GuidanceClearReason, GuidanceCommand,
        GuidanceMarkGeometry, GuidanceMarkSpec, GuidanceScope, GuidanceTargetRef, GuidanceTone,
        Point2,
    };

    let server = SocketServer::start("socket-guidance", serve_unix_socket);

    let mark = GuidanceMarkSpec {
        id: "sock-mark-1".to_string(),
        scope: GuidanceScope {
            session_id: "sess-owner".to_string(),
            generation: 1,
            target: GuidanceTargetRef::default(),
            screen_id: None,
        },
        anchor: GuidanceAnchor::DesktopLogical,
        geometry: GuidanceMarkGeometry::Label {
            position: Point2 { x: 40.0, y: 40.0 },
            text: "Review this field".to_string(),
        },
        tone: GuidanceTone::Guide,
        ttl_ms: Some(10_000),
        reduced_motion: Some(true),
        require_capture_exclusion: false,
        authority: GuidanceAuthority::GuideOnly,
    };

    let created = server.send(OverlayHostMessage::guidance_command(
        GuidanceCommand::UpsertMark {
            mark: Box::new(mark),
        },
    ));
    assert!(created.ok);
    assert_eq!(
        created.guidance_status.as_ref().unwrap().active_mark_count,
        1
    );

    let foreign_remove = server.send(OverlayHostMessage::guidance_command(
        GuidanceCommand::RemoveMark {
            session_id: "sess-foreign".to_string(),
            generation: 1,
            mark_id: "sock-mark-1".to_string(),
            reason: GuidanceClearReason::ExplicitClear,
        },
    ));
    assert!(!foreign_remove.ok);
    assert_eq!(
        foreign_remove
            .guidance_status
            .as_ref()
            .unwrap()
            .active_mark_count,
        1
    );

    let cleared = server.send(OverlayHostMessage::guidance_command(
        GuidanceCommand::ClearSession {
            session_id: "sess-owner".to_string(),
            generation: Some(1),
            reason: GuidanceClearReason::ExplicitClear,
        },
    ));
    assert!(cleared.ok);
    assert_eq!(
        cleared.guidance_status.as_ref().unwrap().active_mark_count,
        0
    );

    server.stop();
}

type ServerThread = thread::JoinHandle<Result<()>>;

/// A server on its own thread. `stop` checks that a shutdown request ends it cleanly.
struct SocketServer {
    path: PathBuf,
    thread: ServerThread,
}

impl SocketServer {
    fn start(name: &str, serve: fn(PathBuf, &Env) -> Result<()>) -> Self {
        let path = unique_temp_dir(name).join("agent-cursor.sock");
        let server_path = path.clone();
        let thread = thread::spawn(move || serve(server_path, &noop_backend()));
        wait_for_socket(&path);
        Self { path, thread }
    }

    fn send(&self, message: OverlayHostMessage) -> OverlayHostReply {
        send(message, || {
            let stream = UnixStream::connect(&self.path)?;
            stream.set_write_timeout(Some(REPLY_TIMEOUT)).ok();
            stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
            Ok(stream)
        })
    }

    fn stop(self) {
        assert!(self.send(request(OverlayHostMessageKind::Shutdown)).ok);
        join(self.thread);
    }
}

struct TcpServer {
    addr: String,
    thread: ServerThread,
}

impl TcpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("reserve tcp port");
        let addr = listener.local_addr().expect("read tcp addr").to_string();
        drop(listener);
        let server_addr = addr.clone();
        let thread = thread::spawn(move || serve_tcp(server_addr, &noop_backend()));
        wait_for_tcp(&addr);
        Self { addr, thread }
    }

    fn send(&self, message: OverlayHostMessage) -> OverlayHostReply {
        send(message, || {
            let stream = TcpStream::connect(&self.addr)?;
            stream.set_write_timeout(Some(REPLY_TIMEOUT)).ok();
            stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
            Ok(stream)
        })
    }

    fn stop(self) {
        assert!(self.send(request(OverlayHostMessageKind::Shutdown)).ok);
        join(self.thread);
    }
}

fn join(server: ServerThread) {
    server
        .join()
        .expect("join overlay host server")
        .expect("server should exit cleanly");
}

fn request(kind: OverlayHostMessageKind) -> OverlayHostMessage {
    OverlayHostMessage {
        version: OVERLAY_HOST_PROTOCOL_VERSION,
        kind,
        state: None,
        gesture: None,
        sequence: None,
        reason: None,
        arrival_wait: None,
        guidance: None,
    }
}

fn set_cursor() -> OverlayHostMessage {
    OverlayHostMessage {
        state: Some(cursor_state()),
        ..request(OverlayHostMessageKind::SetCursor)
    }
}

const REPLY_TIMEOUT: Duration = CLIENT_IO_TIMEOUT.saturating_add(Duration::from_millis(200));

fn send<S: Read + Write>(
    message: OverlayHostMessage,
    connect: impl Fn() -> io::Result<S>,
) -> OverlayHostReply {
    let mut payload = serde_json::to_vec(&message).expect("serialize request");
    payload.push(b'\n');
    let exchange = || -> Result<OverlayHostReply, String> {
        let mut stream = connect().map_err(|e| format!("connect: {e}"))?;
        stream
            .write_all(&payload)
            .and_then(|()| stream.flush())
            .map_err(|e| format!("write request: {e}"))?;
        let mut line = String::new();
        match BufReader::new(stream).read_line(&mut line) {
            Ok(0) => Err("empty reply".to_string()),
            Ok(_) => serde_json::from_str(line.trim_end()).map_err(|_| format!("bad json: {line}")),
            Err(e) => Err(format!("read reply: {e}")),
        }
    };
    let mut last_err = String::new();
    for attempt in 0..8 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(20));
        }
        match exchange() {
            Ok(reply) => return reply,
            Err(error) => last_err = error,
        }
    }
    panic!("overlay host request failed after retries: {last_err}");
}

fn wait_for_socket(path: &Path) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        if path.exists() {
            // Give the event loop a moment to enter accept(); the file can
            // appear before the listener is ready (previous ConnectionRefused
            // flake). No probe connect here — each probe would create an
            // empty connection the server must drain (would block the serial
            // accept loop and overload parallel nextest).
            thread::sleep(Duration::from_millis(20));
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("socket did not appear: {}", path.display());
}

fn wait_for_tcp(addr: &str) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        // Single probe at the end — the TcpListener::bind in the test
        // reserves the port before the server binds, so early probes create
        // empty connections that block the serial accept loop for
        // CLIENT_IO_TIMEOUT each (100ms × 200 probes = 20s). Just wait.
        thread::sleep(Duration::from_millis(20));
        if TcpStream::connect(addr).is_ok() {
            return;
        }
        if started.elapsed() >= Duration::from_millis(100) {
            // After a short grace, the server should be listening; stop
            // probing and let `send` retry on ConnectionRefused instead.
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("TCP listener did not become ready: {addr}");
}

fn cursor_state() -> AgentCursorState {
    AgentCursorState {
        window_handle: None,
        visible: true,
        sequence: 1,
        model_point: Some(AgentCursorPoint {
            x: 10.0,
            y: 20.0,
            coordinate_space: CoordinateSpace::StreamPixels,
            mapping_id: None,
        }),
        native_point: None,
        snapshot_id: None,
        source_action: None,
        updated_at_ms: 42,
    }
}

fn unique_temp_dir(name: &str) -> PathBuf {
    // macOS's per-user `$TMPDIR` is about 50 bytes deep, which leaves too
    // little of the 104-byte `sun_path` for these socket fixtures.
    let root = if cfg!(target_os = "macos") {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    // Two threads can read the same clock value, so a counter tells them apart.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = root.join(format!(
        "sky-cua-overlay-host-{name}-{}-{sequence}",
        std::process::id()
    ));
    // An aborted run whose pid was reused may have left this path behind.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}
