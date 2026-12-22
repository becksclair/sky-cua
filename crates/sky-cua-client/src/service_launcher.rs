use std::io::{BufRead, BufReader, Read, Write};
#[cfg(windows)]
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use sky_cua_mcp::{DaemonClient, McpService};
use sky_cua_platform::config::{
    BrowserControlMode as PlatformBrowserControlMode, resolved_agent_surface_policy_with_env,
    resolved_browser_control_config_with_env,
};
#[cfg(unix)]
use sky_cua_platform::config::{Lifecycle, ViewerMode, resolve_isolated_desktop_selection};
#[cfg(target_os = "macos")]
use sky_cua_platform::process::darwin::MACOS_SERVICE;
use sky_cua_platform::{
    CLIENT_CLEARED_SESSION_ENV_KEYS_ENV, Env,
    model::{
        DoctorSessionEnvRepair, ServiceRequest, ServiceResponse,
        browser_control_mode_from_capabilities,
    },
};
use sky_cua_platform::{CLIENT_SESSION_ENV_REPAIRS_ENV, GRAPHICAL_SESSION_ENV_KEYS};
#[cfg(unix)]
use sky_cua_platform::{SERVICE_SOCKET_PATH_ENV, paths::service_socket_path_with_env};
#[cfg(windows)]
use sky_cua_platform::{SERVICE_TCP_ADDR_ENV, paths::service_tcp_addr_with_env};

#[cfg(unix)]
use crate::isolated_desktop::IsolatedDesktopHandle;
use crate::launch_environment::LaunchEnvironment;

/// An established isolated desktop and the settings its client applies to it.
#[cfg(unix)]
type IsolatedSession = (Arc<IsolatedDesktopHandle>, ViewerMode, Lifecycle);

/// Cap on a single IPC line (request or response). Must match the daemon's
/// `MAX_IPC_LINE_BYTES` in `sky-cua-service`: screenshots travel base64-inline
/// in responses, so this stays generous rather than truncating real replies.
const MAX_IPC_LINE_BYTES: u64 = 64 * 1024 * 1024;
const SERVICE_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// An installed application launch chains bounded stages in the service: the
/// desktop lane wait (10 s), Launch Services (15 s), the window wait with its
/// listing grace (15 s), the exact-window capture (50 s), the closing
/// ownership and focus reads (5 s), and up to three 5 s session resets after
/// a timed-out read. Reading for less would drop a launch that already
/// happened, and the request is never retried after it was written.
const LAUNCH_SERVICE_READ_TIMEOUT: Duration = Duration::from_secs(120);
const SERVICE_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const STARTUP_HEALTH_READ_TIMEOUT: Duration = Duration::from_millis(250);
const STARTUP_HEALTH_WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(150);
const STARTUP_DEADLINE: Duration = Duration::from_secs(24);
#[cfg(unix)]
const STALE_SERVICE_TERMINATION_GRACE: Duration = Duration::from_secs(3);

/// The exact process generation recorded for a socket peer. macOS records the
/// kernel start time beside the pid; other platforms record none and rely on
/// the singleton-lock fence alone.
#[cfg(target_os = "macos")]
type PeerGeneration = sky_cua_platform::process::darwin::ProcessGeneration;
#[cfg(not(target_os = "macos"))]
type PeerGeneration = std::convert::Infallible;

/// The daemon process on the other end of a connection, observed on that
/// connection while it was answering. Only this observation, never an older
/// one, may authorize signalling a stale daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
struct PeerProcess {
    pid: u32,
    /// Exact generation of `pid` (macOS). Always `None` on Linux, whose
    /// replacement path keeps its pid-plus-lock-owner fence unchanged.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    generation: Option<PeerGeneration>,
}

#[derive(Debug, Clone)]
pub struct ServiceClient {
    endpoint: ServiceEndpoint,
    env: Env,
    child: Arc<Mutex<Option<Child>>>,
    cached_stream: Arc<Mutex<Option<EitherStream>>>,
    /// Live handle to the private xpra desktop in isolated mode. `None` on the
    /// non-isolated path. Wrapped in `Arc` because `IsolatedDesktopHandle` owns
    /// a non-`Clone` child and `ServiceClient` is `Clone`; the handle is shared,
    /// not duplicated, so `spawn_service` re-spawns stay sandboxed via the same
    /// handle without re-ensuring xpra.
    #[cfg(unix)]
    isolated: Option<std::sync::Arc<crate::isolated_desktop::IsolatedDesktopHandle>>,
    /// The resolved isolated-desktop lifecycle, recorded alongside the handle so
    /// shutdown can consult it. `Persistent` (the default) leaves the xpra
    /// session running across sessions; `Ephemeral` tears it down when the
    /// client exits. Meaningful only when `isolated` is `Some`.
    #[cfg(unix)]
    isolated_lifecycle: Lifecycle,
}

impl McpService for ServiceClient {
    fn call(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
        ServiceClient::call(self, request)
    }

    fn is_isolated(&self) -> bool {
        ServiceClient::is_isolated(self)
    }
}

impl DaemonClient for ServiceClient {
    #[cfg(target_os = "macos")]
    fn call_mcp_action(
        &self,
        request: &ServiceRequest,
        cancel: Arc<sky_cua_platform::model::CuaCancellation>,
        required_capabilities: &[&str],
    ) -> Result<ServiceResponse> {
        ServiceClient::call_mcp_action(self, request, cancel, required_capabilities)
    }

    #[cfg(target_os = "macos")]
    fn reader_gone(&self) -> bool {
        output_closed(libc::STDOUT_FILENO)
    }
}

impl ServiceClient {
    pub fn connect_or_spawn() -> Result<Self> {
        // Isolated mode: bring up the private xpra desktop and redirect all
        // socket resolution at the isolated daemon BEFORE the endpoint and any
        // probe reads it. A config-resolution error must never brick normal
        // startup, so a bad config logs a warning and falls through to the
        // non-isolated path.
        #[cfg(unix)]
        let isolated = match resolve_isolated_desktop_selection() {
            Ok(cfg) if cfg.enabled => Some(cfg),
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "failed to resolve isolated desktop configuration; \
                     continuing without an isolated desktop"
                );
                None
            }
        };

        #[cfg(unix)]
        let isolated = match isolated {
            Some(cfg) => {
                // Fail closed, not open: if isolated mode was requested but the
                // private desktop cannot be established (missing xpra/openbox/
                // xdotool, unreachable display, no XDG_RUNTIME_DIR, dbus failure),
                // surface a clear error rather than silently falling back to the
                // user's live desktop — a silent fallback would have the agent
                // drive the real screen, defeating the non-interference purpose.
                // Milestone 4 refines this into a structured per-tool diagnostic
                // that keeps non-desktop tools (phone, browser) available; until
                // then a clear hard failure is the safe behavior.
                let handle = IsolatedDesktopHandle::ensure(&cfg).with_context(|| {
                    "isolated desktop was requested (via [isolated_desktop] or \
                     SKY_CUA_ISOLATED_DESKTOP) but could not be established; refusing \
                     to fall back to the user's live desktop. Ensure xpra, openbox, \
                     xdotool, and at-spi2-core are installed and a display is reachable"
                })?;
                // Redirect every socket probe (including the call() re-probe)
                // at the isolated daemon for this client's lifetime. The
                // endpoint and spawn paths both honor SKY_CUA_SERVICE_SOCKET_PATH.
                tracing::debug!(
                    socket = %handle.socket_path().display(),
                    "redirecting the sky-cua-service socket at the isolated daemon"
                );
                // SAFETY: this runs inside `block_on` on a multi-thread runtime,
                // so worker threads exist — but they are parked and never touch
                // the process environment. `connect_or_spawn` does no `tokio::spawn`,
                // and the only readers of SKY_CUA_SERVICE_SOCKET_PATH
                // (service_socket_path_for_launch_environment, ServiceEndpoint::new)
                // run on this startup thread before `serve` spawns any task, so the
                // mutation is effectively single-threaded. It is set once at startup.
                unsafe {
                    std::env::set_var(SERVICE_SOCKET_PATH_ENV, handle.socket_path());
                }
                Some((Arc::new(handle), cfg.viewer, cfg.lifecycle))
            }
            None => None,
        };

        Self::connect_or_spawn_with_env(
            Env::process(),
            #[cfg(unix)]
            isolated,
        )
    }

    fn connect_or_spawn_with_env(
        env: Env,
        #[cfg(unix)] isolated: Option<IsolatedSession>,
    ) -> Result<Self> {
        // In isolated mode the daemon's health-equality expectations must be the
        // sandbox graphical session, not the client's host (Wayland) session;
        // otherwise the sandboxed daemon (DISPLAY=:N, XDG_SESSION_TYPE=x11, no
        // WAYLAND_DISPLAY) is permanently rejected as "stale". The non-isolated
        // path keeps the probed host launch environment byte-for-byte.
        #[cfg(unix)]
        let launch_environment = match &isolated {
            Some((handle, _, _)) => {
                LaunchEnvironment::for_isolated_daemon(&handle.spawn_env(), &handle.removed_env())
            }
            None => LaunchEnvironment::probe(&env),
        };
        #[cfg(not(unix))]
        let launch_environment = LaunchEnvironment::probe(&env);
        // Resolve policy before touching an existing singleton. A malformed
        // per-process override must fail this client, never classify a healthy
        // shared daemon as stale and replace it.
        if resolved_agent_surface_policy_with_env(&env)
            .map_err(anyhow::Error::msg)?
            .browser
        {
            resolved_browser_control_config_with_env(&env).map_err(anyhow::Error::msg)?;
        }
        let client = Self::new(&launch_environment, env)?;
        #[cfg(unix)]
        let client = match &isolated {
            Some((handle, _, lifecycle)) => {
                client.with_isolated(std::sync::Arc::clone(handle), *lifecycle)
            }
            None => client,
        };
        let deadline = Instant::now() + STARTUP_DEADLINE;
        // Healthy compatible startup remains lock-free.
        match client.startup_health(&launch_environment) {
            Ok(_) => {
                #[cfg(unix)]
                if let Some((handle, viewer, _)) = &isolated {
                    launch_isolated_viewer(handle, *viewer);
                }
                return Ok(client);
            }
            Err(error) => {
                if error.downcast_ref::<SharedDaemonConflict>().is_some() {
                    return Err(error);
                }
                #[cfg(windows)]
                if is_stale_startup_health_error(&error) {
                    return Err(anyhow!(
                        "existing sky-cua-service is stale ({error}) and automatic daemon replacement is not implemented on Windows"
                    ));
                }
                client
                    .ensure_service_healthy(&launch_environment, deadline)
                    .map_err(|failure| {
                        // The CLI prints only the outer error. For an installed app,
                        // the launch failure explains how to recover from a missing socket.
                        #[cfg(target_os = "macos")]
                        if service_path(&client.env).ends_with(MACOS_SERVICE) {
                            return anyhow!("{failure:#}");
                        }
                        failure.context(format!("after initial startup health failed: {error:#}"))
                    })?;
            }
        }
        #[cfg(unix)]
        if let Some((handle, viewer, _)) = &isolated {
            launch_isolated_viewer(handle, *viewer);
        }
        Ok(client)
    }

    fn startup_health(&self, launch_environment: &LaunchEnvironment) -> Result<ServiceResponse> {
        self.startup_health_before(
            launch_environment,
            Instant::now() + STARTUP_HEALTH_READ_TIMEOUT,
        )
    }

    fn startup_health_before(
        &self,
        launch_environment: &LaunchEnvironment,
        deadline: Instant,
    ) -> Result<ServiceResponse> {
        let remaining = remaining_before(deadline, "startup health probe")?;
        let timeout = remaining.min(STARTUP_HEALTH_READ_TIMEOUT);
        // Lifecycle decisions must never use a stream cached from an earlier
        // daemon generation.
        let (response, owner, stream) = self.call_fresh_with_timeouts_with_peer(
            &ServiceRequest::Health,
            timeout,
            remaining.min(STARTUP_HEALTH_WRITE_TIMEOUT),
            deadline,
        )?;
        if resolved_agent_surface_policy_with_env(&self.env)
            .map_err(anyhow::Error::msg)?
            .browser
        {
            let reported_mode = reported_browser_control_mode(&response);
            ensure_browser_control_mode_compatible(PlatformBrowserControlMode::Browse, reported_mode).map_err(
                |detail| {
                    let has_mode = matches!(&response, ServiceResponse::Health { capabilities, .. }
                        if capabilities.iter().any(|c| c.starts_with("browser_control.mode=")));
                    if has_mode && !self.is_isolated() {
                        anyhow!(SharedDaemonConflict {
                            detail: format!("existing shared sky-cua browser daemon is incompatible and was left running: {detail}. Restart Sky with OpenCode Browse."),
                        })
                    } else {
                        anyhow!(StaleStartupService { detail, owner })
                    }
                },
            )?;
            #[cfg(unix)]
            crate::launch_environment::ensure_health_satisfies_browser_env(
                &response,
                launch_environment.repaired_desktop_var("XDG_RUNTIME_DIR"),
                self.is_isolated(),
                &self.env,
            )
            .map_err(|error| {
                anyhow!(SharedDaemonConflict {
                    detail: error.to_string()
                })
            })?;
        }
        if let Err(error) = launch_environment.ensure_startup_health(&response, true, &self.env) {
            // Desktop session staleness (DISPLAY rotation, XDG_RUNTIME_DIR change, etc.)
            // must self-heal via restart even for persistent browser daemons.
            // The browser daemon is unusable with a stale display; leaving it
            // running (SharedDaemonConflict) produces a permanent
            // "server unavailable" instead of converging to the new session.
            return Err(anyhow!(StaleStartupService {
                detail: error.to_string(),
                owner,
            }));
        }
        // A rebuilt service binary makes the running daemon stale the same
        // way a changed desktop session does.
        #[cfg(target_os = "macos")]
        if let Some(detail) = owner
            .and_then(|owner| owner.generation)
            .and_then(|generation| {
                service_binary_rebuilt_detail(&service_path(&self.env), &generation)
            })
        {
            return Err(anyhow!(StaleStartupService { detail, owner }));
        }
        self.store_cached_stream(stream);
        Ok(response)
    }

    pub fn clear_portal_tokens(&self) -> Result<ServiceResponse> {
        self.call(&ServiceRequest::ResetPortalTokens)
    }

    /// Whether this client drives the private isolated xpra desktop.
    ///
    /// True only when isolated mode was requested and the desktop was
    /// successfully established (the client holds a live handle). Tools that
    /// must never touch the user's live session — e.g. launching applications —
    /// gate on this.
    #[cfg(unix)]
    #[must_use]
    pub fn is_isolated(&self) -> bool {
        self.isolated.is_some()
    }

    #[cfg(not(unix))]
    #[must_use]
    pub fn is_isolated(&self) -> bool {
        false
    }

    /// Tear down the private xpra desktop when the resolved lifecycle is
    /// [`Lifecycle::Ephemeral`]. A no-op on the non-isolated path and on
    /// [`Lifecycle::Persistent`] (where the session is reused across agent
    /// sessions and stopped only on explicit `isolated-desktop stop`).
    ///
    /// Best-effort: a teardown failure logs a warning and returns `Ok(())` so the
    /// MCP shutdown seam never changes its exit code on a failed reap. Stopping
    /// the xpra session, reaping a client-owned sandbox bus, and removing a stale
    /// `/tmp/.X<N>-lock` are all delegated to [`IsolatedDesktopHandle::stop`],
    /// which filters strictly by the known display number so it can never touch
    /// the user's real session.
    ///
    /// [`IsolatedDesktopHandle::stop`]: crate::isolated_desktop::IsolatedDesktopHandle::stop
    #[cfg(unix)]
    pub fn shutdown_isolated_if_ephemeral(&self) {
        let Some(handle) = self.isolated.as_ref() else {
            return;
        };
        if self.isolated_lifecycle != Lifecycle::Ephemeral {
            return;
        }
        if let Err(error) = handle.stop() {
            tracing::warn!(
                %error,
                xpra_display = %handle.display(),
                "failed to tear down the ephemeral isolated desktop on shutdown \
                 (best-effort)"
            );
        } else {
            tracing::info!(
                xpra_display = %handle.display(),
                "tore down the ephemeral isolated desktop on client shutdown"
            );
        }
    }

    /// On non-Unix targets there is no isolated desktop, so shutdown teardown is
    /// a no-op. Present so the shutdown seam in `main` can call it unconditionally.
    #[cfg(not(unix))]
    pub fn shutdown_isolated_if_ephemeral(&self) {}

    /// A mutation owns its socket through the final reply. Never cache or
    /// replay it, even when cancellation races a write or the reply is lost.
    #[cfg(target_os = "macos")]
    pub(crate) fn call_mcp_action(
        &self,
        request: &ServiceRequest,
        cancel: Arc<sky_cua_platform::model::CuaCancellation>,
        required_capabilities: &[&str],
    ) -> Result<ServiceResponse> {
        let stream = self.endpoint.connect()?;
        self.check_installed_peer(&stream, false)?;
        let EitherStream::Unix(socket) = &stream;
        let signal = socket.try_clone()?;
        let failure = |code: &str, message: String| ServiceResponse::Error {
            ok: false,
            code: code.into(),
            message,
            session_id: None,
            turn_id: None,
            retry: Some("never".into()),
        };
        // Startup health may belong to a daemon that has already exited.
        // Negotiate on the mutation socket itself, without a retry.
        let stream = if required_capabilities.is_empty() {
            stream
        } else {
            let (health, stream, _) = self.perform_call_on_stream(
                stream,
                &ServiceRequest::Health,
                SERVICE_READ_TIMEOUT,
                SERVICE_WRITE_TIMEOUT,
            )?;
            if !health_supports_capabilities(&health, required_capabilities) {
                return Ok(failure(
                    "SKY_CUA_CAPABILITY_MISSING",
                    format!("Service must support {}", required_capabilities.join(", ")),
                ));
            }
            stream
        };
        if cancel.is_cancelled() || output_closed(libc::STDOUT_FILENO) {
            return Ok(failure(
                "Cancelled",
                "desktop input cancelled before dispatch".into(),
            ));
        }
        let watch = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_millis(10)) => {
                        if output_closed(libc::STDOUT_FILENO) { break; }
                    }
                }
            }
            let _ = signal.shutdown(std::net::Shutdown::Write);
        });
        let result = self.perform_call_on_stream(
            stream,
            request,
            SERVICE_READ_TIMEOUT,
            SERVICE_WRITE_TIMEOUT,
        );
        watch.abort();
        match result {
            Ok((response, _, _)) => Ok(response),
            Err(error @ CallFailure::AfterWrite(_)) => Ok(failure(
                "CuaActionOutcomeUnknown",
                ambiguous_failure_error(error.into()).to_string(),
            )),
            Err(error) => Err(error.into()),
        }
    }

    pub fn call_negotiated(
        &self,
        request: &ServiceRequest,
        required_capabilities: &[&str],
    ) -> Result<ServiceResponse> {
        if required_capabilities.is_empty() {
            return self.call(request);
        }
        let read_timeout = read_timeout_for(request);
        match self.call_negotiated_once(request, required_capabilities, read_timeout) {
            Ok(response) => Ok(response),
            Err(first_error) => {
                if !should_retry_error(request, &first_error) {
                    return Err(ambiguous_failure_error(first_error));
                }
                self.clear_cached_stream();
                self.reap_exited_child()?;
                let launch_environment = self.recovery_launch_environment();
                let first_detail = format!("{first_error:#}");
                self.ensure_service_healthy(&launch_environment, Instant::now() + STARTUP_DEADLINE)
                    .with_context(|| format!("after service call failed: {first_detail}"))?;
                self.call_negotiated_once(request, required_capabilities, read_timeout)
                    .with_context(|| format!("after service call failed: {first_detail}"))
            }
        }
    }

    fn call_negotiated_once(
        &self,
        request: &ServiceRequest,
        required_capabilities: &[&str],
        read_timeout: Duration,
    ) -> Result<ServiceResponse> {
        let stream = self.endpoint.connect().map_err(CallFailure::BeforeWrite)?;
        #[cfg(target_os = "macos")]
        self.check_installed_peer(&stream, false)
            .map_err(CallFailure::BeforeWrite)?;
        let (health, stream, _) = self
            .perform_call_on_stream(
                stream,
                &ServiceRequest::Health,
                SERVICE_READ_TIMEOUT,
                SERVICE_WRITE_TIMEOUT,
            )
            .map_err(|failure| CallFailure::BeforeWrite(failure.into()))?;
        if !health_supports_capabilities(&health, required_capabilities) {
            return Ok(ServiceResponse::Error {
                ok: false,
                code: "SKY_CUA_CAPABILITY_MISSING".to_string(),
                message: format!("Service must support {}", required_capabilities.join(", ")),
                session_id: None,
                turn_id: None,
                retry: Some("never".to_string()),
            });
        }
        let (response, stream, _) =
            self.perform_call_on_stream(stream, request, read_timeout, SERVICE_WRITE_TIMEOUT)?;
        self.store_cached_stream(stream);
        Ok(response)
    }

    pub fn mac_compact_map(
        &self,
        context: sky_cua_platform::model::CuaRequestContext,
        target: Option<sky_cua_platform::model::MacWindowTarget>,
        frontmost: bool,
        options: sky_cua_platform::model::MacCompactMapOptions,
    ) -> Result<ServiceResponse> {
        let request = ServiceRequest::MacCompactMap {
            context,
            target,
            frontmost,
            options,
        };
        self.call_negotiated(&request, &[sky_cua_platform::model::MAC_COMPACT_MAP_V1])
    }

    pub fn mac_operator_session(
        &self,
        context: sky_cua_platform::model::CuaRequestContext,
        action: sky_cua_platform::model::OperatorSessionAction,
    ) -> Result<ServiceResponse> {
        let request = ServiceRequest::MacOperatorSession {
            context,
            action: Box::new(action),
        };
        self.call_negotiated(
            &request,
            &[sky_cua_platform::model::MAC_OPERATOR_SESSION_V1],
        )
    }

    /// Guide-only overlay marks. Negotiates `mac.guidance.v1` alone: the
    /// capability is independent of every input or mutation grant.
    pub fn mac_guidance(
        &self,
        context: sky_cua_platform::model::CuaRequestContext,
        action: sky_cua_platform::model::MacGuidanceAction,
    ) -> Result<ServiceResponse> {
        let request = ServiceRequest::MacGuidance {
            context,
            action: Box::new(action),
        };
        self.call_negotiated(&request, &[sky_cua_platform::model::MAC_GUIDANCE_V1])
    }

    pub fn call(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
        let read_timeout = read_timeout_for(request);
        match self.call_with_timeouts(request, read_timeout, SERVICE_WRITE_TIMEOUT) {
            Ok(response) => Ok(response),
            Err(first_error) => {
                // A respawn-then-retry re-sends the identical request. That's
                // only safe when the request is idempotent, or the first
                // failure provably preceded daemon receipt (so nothing was
                // ever executed to double up on).
                if !should_retry_error(request, &first_error) {
                    return Err(ambiguous_failure_error(first_error));
                }
                self.reap_exited_child()?;
                let launch_environment = self.recovery_launch_environment();
                let first_detail = format!("{first_error:#}");
                self.ensure_service_healthy(&launch_environment, Instant::now() + STARTUP_DEADLINE)
                    .with_context(|| format!("after service call failed: {first_detail}"))?;
                self.call_with_timeouts(request, read_timeout, SERVICE_WRITE_TIMEOUT)
                    .with_context(|| format!("after service call failed: {first_detail}"))
            }
        }
    }

    /// The launch environment to use when `call()` recovers by re-spawning the
    /// daemon. In isolated mode the daemon's health expectations are the sandbox
    /// graphical session (so a re-spawn is not rejected as "stale"); otherwise
    /// the host environment is re-probed exactly as before.
    fn recovery_launch_environment(&self) -> LaunchEnvironment {
        #[cfg(unix)]
        if let Some(handle) = self.isolated.as_ref() {
            return LaunchEnvironment::for_isolated_daemon(
                &handle.spawn_env(),
                &handle.removed_env(),
            );
        }
        LaunchEnvironment::probe(&self.env)
    }

    fn take_cached_stream(&self) -> Option<EitherStream> {
        self.cached_stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    fn store_cached_stream(&self, stream: EitherStream) {
        let _ = self
            .cached_stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(stream);
    }

    fn clear_cached_stream(&self) {
        let _ = self
            .cached_stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    fn call_with_timeouts(
        &self,
        request: &ServiceRequest,
        read_timeout: Duration,
        write_timeout: Duration,
    ) -> Result<ServiceResponse> {
        self.call_with_timeouts_with_peer(request, read_timeout, write_timeout)
            .map(|(response, _)| response)
    }

    fn call_with_timeouts_with_peer(
        &self,
        request: &ServiceRequest,
        read_timeout: Duration,
        write_timeout: Duration,
    ) -> Result<(ServiceResponse, Option<PeerProcess>)> {
        // Attempt 1: try cached stream if available.
        if let Some(stream) = self.take_cached_stream() {
            match self.perform_call_on_stream(stream, request, read_timeout, write_timeout) {
                Ok((response, stream, owner)) => {
                    self.store_cached_stream(stream);
                    return Ok((response, owner));
                }
                Err(failure) if cached_stream_is_dead(&failure) => {
                    self.clear_cached_stream();
                    // Cache invalidation (dropping a dead cached stream) is
                    // orthogonal to whether re-sending the request is safe.
                    // Only fall through to attempt 2 when this exact request
                    // may be safely repeated.
                    if !should_retry(request, &failure) {
                        return Err(ambiguous_failure_error(failure.into()));
                    }
                }
                Err(failure) => {
                    // A non-stale error from the cached stream is an
                    // application-level failure (e.g. a daemon error
                    // response), not a connection problem — return it
                    // directly rather than retrying with a fresh connect.
                    self.clear_cached_stream();
                    return Err(failure.into());
                }
            }
        }

        // Attempt 2: fresh connection.
        let stream = self.endpoint.connect().map_err(CallFailure::BeforeWrite)?;
        #[cfg(target_os = "macos")]
        self.check_installed_peer(&stream, false)
            .map_err(CallFailure::BeforeWrite)?;
        let (response, stream, owner) =
            self.perform_call_on_stream(stream, request, read_timeout, write_timeout)?;
        self.store_cached_stream(stream);
        Ok((response, owner))
    }

    // A long-lived MCP client can reconnect after a developer daemon has
    // claimed the socket. Check every new connection before sending a request.
    #[cfg(target_os = "macos")]
    fn check_installed_peer(&self, stream: &EitherStream, startup: bool) -> Result<()> {
        use sky_cua_platform::process::darwin;

        let service = service_path(&self.env);
        let Some(app_bundle) = darwin::installed_bundle_root(&service) else {
            return Ok(());
        };
        let owner = stream.peer_process();
        let path = owner.and_then(|peer| darwin::process_executable_path(peer.pid));
        if let (Some(peer), Some(exe_path)) = (owner, path.as_deref())
            && installed_peer_matches(exe_path, &service)
            && darwin::verify_peer_code_signature(peer.pid, &app_bundle).is_ok()
        {
            return Ok(());
        }
        // An upgrade can unlink or replace the old executable. Only the lifecycle
        // probe may contact that generation to verify and replace it.
        if startup
            && let Some(peer) = owner
            && path
                .as_deref()
                .is_none_or(|exe| !exe.is_file() || installed_peer_matches(exe, &service))
            && peer
                .generation
                .and_then(|generation| service_binary_rebuilt_detail(&service, &generation))
                .is_some()
            && darwin::verify_stale_upgrade_peer_signature(peer.pid, &app_bundle).is_ok()
        {
            return Ok(());
        }
        Err(anyhow!(SharedDaemonConflict {
            detail: format!(
                "Cannot verify Sky CUA Service on {}. Quit the other daemon or choose a separate SKY_CUA_SERVICE_SOCKET_PATH. If macOS launched a relocated copy, quit it and reinstall Sky CUA.",
                self.endpoint
            ),
        }))
    }

    fn call_fresh_with_timeouts_with_peer(
        &self,
        request: &ServiceRequest,
        read_timeout: Duration,
        write_timeout: Duration,
        deadline: Instant,
    ) -> Result<(ServiceResponse, Option<PeerProcess>, EitherStream)> {
        self.clear_cached_stream();
        let stream = self
            .endpoint
            .connect_before(deadline)
            .map_err(CallFailure::BeforeWrite)?;
        #[cfg(target_os = "macos")]
        self.check_installed_peer(&stream, true)?;
        let (response, stream, owner) =
            self.perform_call_on_stream(stream, request, read_timeout, write_timeout)?;
        Ok((response, owner, stream))
    }

    fn perform_call_on_stream(
        &self,
        mut stream: EitherStream,
        request: &ServiceRequest,
        read_timeout: Duration,
        write_timeout: Duration,
    ) -> Result<(ServiceResponse, EitherStream, Option<PeerProcess>), CallFailure> {
        let owner = stream.peer_process();
        stream
            .set_read_timeout(Some(read_timeout))
            .context("failed to set a read timeout on the sky-cua-service socket")
            .map_err(CallFailure::BeforeWrite)?;
        stream
            .set_write_timeout(Some(write_timeout))
            .context("failed to set a write timeout on the sky-cua-service socket")
            .map_err(CallFailure::BeforeWrite)?;
        let payload = serde_json::to_vec(request).map_err(|error| {
            CallFailure::BeforeWrite(
                anyhow::Error::new(error).context("failed to serialize request"),
            )
        })?;
        stream
            .write_all(&payload)
            .map_err(|error| CallFailure::AfterWrite(error.into()))?;
        stream
            .write_all(b"\n")
            .map_err(|error| CallFailure::AfterWrite(error.into()))?;
        stream
            .flush()
            .map_err(|error| CallFailure::AfterWrite(error.into()))?;

        // Everything past this point runs after the request has been written
        // (and flushed) to the daemon: the daemon may already have received
        // and executed it, so any failure from here on is classified
        // `AfterWrite` and is not safe to blind-retry for a non-idempotent
        // request (see `should_retry`).
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let read = {
            let mut limited = (&mut reader).take(MAX_IPC_LINE_BYTES);
            limited
                .read_line(&mut line)
                .map_err(|error| CallFailure::AfterWrite(error.into()))?
        };
        if read == 0 || line.trim().is_empty() {
            return Err(CallFailure::AfterWrite(anyhow!(
                "sky-cua-service connection closed before response"
            )));
        }
        if read as u64 == MAX_IPC_LINE_BYTES && !line.ends_with('\n') {
            return Err(CallFailure::AfterWrite(anyhow!(
                "sky-cua-service response exceeded {MAX_IPC_LINE_BYTES} bytes without a newline"
            )));
        }
        let response: ServiceResponse = serde_json::from_str(line.trim_end())
            .map_err(|error| CallFailure::AfterWrite(error.into()))?;
        let stream = reader.into_inner();
        Ok((response, stream, owner))
    }

    fn new(launch_environment: &LaunchEnvironment, env: Env) -> Result<Self> {
        Ok(Self {
            endpoint: ServiceEndpoint::new(launch_environment, &env)?,
            env,
            child: Arc::new(Mutex::new(None)),
            cached_stream: Arc::new(Mutex::new(None)),
            #[cfg(unix)]
            isolated: None,
            #[cfg(unix)]
            isolated_lifecycle: Lifecycle::Persistent,
        })
    }

    /// Attach a live isolated-desktop handle and its resolved lifecycle to this
    /// client, consuming and returning `self` so the caller can shadow without an
    /// `unused_mut` warning on the non-isolated path. Used only when isolated
    /// mode is enabled.
    #[cfg(unix)]
    fn with_isolated(
        mut self,
        handle: std::sync::Arc<crate::isolated_desktop::IsolatedDesktopHandle>,
        lifecycle: Lifecycle,
    ) -> Self {
        self.isolated = Some(handle);
        self.isolated_lifecycle = lifecycle;
        self
    }

    fn spawn_service(&self, launch_environment: &LaunchEnvironment) -> Result<()> {
        let mut child_guard = self
            .child
            .lock()
            .map_err(|_| anyhow!("sky-cua-service child state mutex was poisoned"))?;
        if let Some(child) = child_guard.as_mut()
            && child.try_wait()?.is_none()
        {
            return Ok(());
        }

        // Drop any cached stream from a previous service process before
        // spawning a new one so we don't write to a dead socket.
        self.clear_cached_stream();

        let service_path = service_path(&self.env);
        let log_stem = self.endpoint.daemon_log_stem();
        let mut command = service_command(&service_path);
        command
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(crate::daemon_log::daemon_stderr_destination(
                &log_stem, &self.env,
            ));

        // Tell the daemon where its per-endpoint log lives so it can size-cap
        // and rotate its own tracing output at runtime, instead of appending
        // without bound until its next launch. The inherited stderr above
        // captures pre-tracing-init output; the daemon then keeps fd 2 pointed
        // at the live log across rotations (unix), so panics follow it too; the
        // daemon routes steady-state tracing to this path via its self-rotating
        // writer. Absent this var, the daemon falls back to plain stderr.
        if let Some(log_path) = crate::daemon_log::daemon_log_path(&log_stem, &self.env) {
            command.env(sky_cua_platform::DAEMON_LOG_PATH_ENV, log_path);
        }

        configure_launch_environment_env(&mut command, launch_environment);

        self.endpoint.configure_service_command(&mut command);

        // Apply the isolated-desktop sandbox env LAST so it wins over both the
        // repaired desktop vars and the socket env: DISPLAY=:N, XDG_SESSION_TYPE=x11,
        // QT_QPA_PLATFORM=xcb, GDK_BACKEND=x11, DBUS_SESSION_BUS_ADDRESS,
        // NO_AT_BRIDGE=0, ACCESSIBILITY_ENABLED=1, the isolated socket, and
        // WAYLAND_DISPLAY / stale AT_SPI_BUS_ADDRESS removed. call()->spawn_service
        // reuses self.isolated, so re-spawns stay sandboxed without re-ensuring xpra.
        #[cfg(unix)]
        if let Some(handle) = self.isolated.as_ref() {
            for (key, value) in handle.spawn_env() {
                command.env(key, value);
            }
            for key in handle.removed_env() {
                command.env_remove(key);
            }
        }

        // Launch Services owns the app. Reap only the short-lived opener here.
        #[cfg(target_os = "macos")]
        if let Some(app_bundle) =
            sky_cua_platform::process::darwin::installed_bundle_root(&service_path)
        {
            if let Err(reason) =
                sky_cua_platform::process::darwin::verify_installed_bundle_signature(&app_bundle)
            {
                anyhow::bail!(
                    "could not verify {} before Launch Services open ({reason}). Check the daemon log and reinstall Sky CUA Service.",
                    service_path.display(),
                );
            }
            let output =
                sky_cua_platform::process::run_with_timeout(&mut command, Duration::from_secs(5))?;
            if !output.status.success() {
                anyhow::bail!(
                    "could not open {} via Launch Services ({}). Check the daemon log and reinstall Sky CUA Service.",
                    service_path.display(),
                    output.status
                );
            }
            return Ok(());
        }
        let child = command
            .spawn()
            .with_context(|| format!("failed to spawn service at {}", service_path.display()))?;
        *child_guard = Some(child);
        Ok(())
    }

    fn wait_for_startup_health_before(
        &self,
        launch_environment: &LaunchEnvironment,
        deadline: Instant,
    ) -> Result<()> {
        loop {
            let last_error = match self.startup_health_before(launch_environment, deadline) {
                Ok(_) => return Ok(()),
                Err(error) if error.downcast_ref::<SharedDaemonConflict>().is_some() => {
                    return Err(error);
                }
                Err(error) => error,
            };
            self.reap_exited_child()?;
            if !sleep_before(deadline, STARTUP_POLL_INTERVAL) {
                return Err(anyhow!(
                    "timed out during health convergence for sky-cua-service on {}; last health error: {last_error:#}",
                    self.endpoint,
                ));
            }
        }
    }

    fn reap_exited_child(&self) -> Result<()> {
        let mut child_guard = self
            .child
            .lock()
            .map_err(|_| anyhow!("sky-cua-service child state mutex was poisoned"))?;
        if let Some(child) = child_guard.as_mut()
            && child.try_wait()?.is_some()
        {
            *child_guard = None;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn ensure_service_healthy(
        &self,
        launch_environment: &LaunchEnvironment,
        deadline: Instant,
    ) -> Result<()> {
        let ServiceEndpoint::Unix(socket_path) = &self.endpoint;
        let mut waited_for_lifecycle_actor = false;
        loop {
            if let Some(_lease) = crate::daemon_singleton::LifecycleLease::try_acquire(socket_path)?
            {
                return self.coordinate_lifecycle_as_lease_holder(
                    launch_environment,
                    deadline,
                    waited_for_lifecycle_actor,
                );
            }
            waited_for_lifecycle_actor = true;

            // Another lifecycle actor owns startup/replacement. Follow its
            // winner through fresh userspace connects; the socket backlog is
            // not used as a replacement queue.
            let last_error = match self.startup_health_before(launch_environment, deadline) {
                Ok(_) => return Ok(()),
                Err(error) if error.downcast_ref::<SharedDaemonConflict>().is_some() => {
                    return Err(error);
                }
                Err(error) => error,
            };
            if !sleep_before(deadline, STARTUP_POLL_INTERVAL) {
                return Err(anyhow!(
                    "timed out waiting for the sky-cua-service lifecycle lease or a compatible winner on {}; last probe error: {last_error:#}",
                    self.endpoint,
                ));
            }
        }
    }

    #[cfg(unix)]
    fn coordinate_lifecycle_as_lease_holder(
        &self,
        launch_environment: &LaunchEnvironment,
        deadline: Instant,
        waited_for_lifecycle_actor: bool,
    ) -> Result<()> {
        let mut may_replace_stale_owner = !waited_for_lifecycle_actor;
        loop {
            // Re-probe after lease acquisition and after every owner race. An
            // observation from before this probe never authorizes a signal.
            match self.startup_health_before(launch_environment, deadline) {
                Ok(_) => return Ok(()),
                Err(error) if error.downcast_ref::<SharedDaemonConflict>().is_some() => {
                    return Err(error);
                }
                Err(error) if is_stale_startup_health_error(&error) => {
                    let owner = error
                        .downcast_ref::<StaleStartupService>()
                        .and_then(|stale| stale.owner)
                        .ok_or_else(|| {
                            stale_owner_without_exact_generation_error(&self.endpoint)
                        })?;
                    if !may_replace_stale_owner {
                        return Err(anyhow!(SharedDaemonGenerationConflict {
                            current_owner: owner.pid,
                        }));
                    }
                    match self
                        .endpoint
                        .terminate_fresh_stale_owner(owner)
                        .context("failed during stale-owner termination")?
                    {
                        StaleOwnerTermination::Signalled => {
                            self.clear_cached_stream();
                            let graceful_deadline =
                                stale_termination_deadline(deadline, Instant::now());
                            self.endpoint
                                .wait_for_singleton_release_before(graceful_deadline)
                                .context(
                                    "stale sky-cua-service did not release its singleton within the 3-second SIGTERM grace",
                                )?;
                            break;
                        }
                        StaleOwnerTermination::GenerationChanged => {
                            // The stale response no longer describes the lock
                            // owner. Keep the lifecycle lease and inspect the
                            // successor from a new connection, but never signal
                            // that successor from this lifecycle attempt.
                            may_replace_stale_owner = false;
                            self.clear_cached_stream();
                            continue;
                        }
                    }
                }
                Err(_) => {
                    // A daemon may hold its authoritative singleton while its
                    // socket is temporarily absent/refusing connections. Give
                    // that generation time to converge rather than spawning a
                    // competing process.
                    if !self.endpoint.singleton_lock_is_available()? {
                        if !sleep_before(deadline, STARTUP_POLL_INTERVAL) {
                            return Err(anyhow!(
                                "sky-cua-service startup deadline expired while waiting for the singleton owner on {} to publish a healthy socket",
                                self.endpoint
                            ));
                        }
                        continue;
                    }
                    break;
                }
            }
        }

        remaining_before(deadline, "service spawn")?;
        self.spawn_service(launch_environment)
            .context("failed during sky-cua-service spawn")?;
        self.wait_for_startup_health_before(launch_environment, deadline)
    }

    #[cfg(windows)]
    fn ensure_service_healthy(
        &self,
        launch_environment: &LaunchEnvironment,
        deadline: Instant,
    ) -> Result<()> {
        self.spawn_service(launch_environment)?;
        self.wait_for_startup_health_before(launch_environment, deadline)
    }
}

fn reported_browser_control_mode(response: &ServiceResponse) -> Option<PlatformBrowserControlMode> {
    let ServiceResponse::Health { capabilities, .. } = response else {
        return None;
    };
    browser_control_mode_from_capabilities(capabilities)
}

fn ensure_browser_control_mode_compatible(
    requested: PlatformBrowserControlMode,
    reported: Option<PlatformBrowserControlMode>,
) -> std::result::Result<(), String> {
    if !cfg!(unix) || reported == Some(requested) {
        return Ok(());
    }
    Err(format!(
        "browser-control mode mismatch: client requested {requested:?}, daemon reported {}",
        reported.map_or("unknown".to_owned(), |mode| format!("{mode:?}"))
    ))
}

#[derive(Debug, Clone)]
enum ServiceEndpoint {
    #[cfg(unix)]
    Unix(PathBuf),
    #[cfg(windows)]
    Tcp(String),
}

impl ServiceEndpoint {
    fn new(launch_environment: &LaunchEnvironment, env: &Env) -> Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::Unix(service_socket_path_for_launch_environment(
                launch_environment,
                env,
            )))
        }
        #[cfg(windows)]
        {
            let _ = launch_environment;
            Ok(Self::Tcp(resolve_service_tcp_addr(env)?))
        }
    }

    fn connect(&self) -> Result<EitherStream> {
        match self {
            #[cfg(unix)]
            Self::Unix(path) => UnixStream::connect(path)
                .with_context(|| {
                    format!(
                        "failed to connect to sky-cua-service socket {}",
                        path.display()
                    )
                })
                .map(EitherStream::Unix),
            #[cfg(windows)]
            Self::Tcp(addr) => TcpStream::connect(addr)
                .with_context(|| {
                    format!("failed to connect to sky-cua-service TCP endpoint {addr}")
                })
                .map(EitherStream::Tcp),
        }
    }

    fn connect_before(&self, deadline: Instant) -> Result<EitherStream> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Unix(path) => connect_unix_before(path, deadline).map(EitherStream::Unix),
            // BSD Unix-domain connect never queues on a full backlog (it fails
            // with ECONNREFUSED at once), so a blocking connect is bounded.
            #[cfg(all(unix, not(target_os = "linux")))]
            Self::Unix(path) => {
                let _ = deadline;
                UnixStream::connect(path)
                    .with_context(|| {
                        format!(
                            "failed to connect to sky-cua-service socket {}",
                            path.display()
                        )
                    })
                    .map(EitherStream::Unix)
            }
            #[cfg(windows)]
            Self::Tcp(addr) => {
                let _ = deadline;
                TcpStream::connect(addr)
                    .with_context(|| {
                        format!("failed to connect to sky-cua-service TCP endpoint {addr}")
                    })
                    .map(EitherStream::Tcp)
            }
        }
    }

    /// One log per daemon endpoint: the default daemon and an isolated-desktop
    /// daemon (distinct socket) must not interleave in a single file.
    fn daemon_log_stem(&self) -> String {
        match self {
            #[cfg(unix)]
            Self::Unix(path) => {
                let socket_stem = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "service".to_string());
                format!("daemon-{socket_stem}")
            }
            #[cfg(windows)]
            Self::Tcp(_) => "daemon-service".to_string(),
        }
    }

    fn configure_service_command(&self, command: &mut Command) {
        match self {
            #[cfg(unix)]
            Self::Unix(path) => {
                command.env(SERVICE_SOCKET_PATH_ENV, path);
            }
            #[cfg(windows)]
            Self::Tcp(addr) => {
                command.env(SERVICE_TCP_ADDR_ENV, addr);
            }
        }
    }

    #[cfg(unix)]
    fn terminate_fresh_stale_owner(&self, observed: PeerProcess) -> Result<StaleOwnerTermination> {
        let Self::Unix(path) = self;
        let observed_peer_pid = observed.pid;
        let current_owner = crate::daemon_singleton::read_owner_pid(path)?;
        if current_owner != Some(observed_peer_pid) {
            return Ok(StaleOwnerTermination::GenerationChanged);
        }
        #[cfg(not(target_os = "macos"))]
        if !crate::daemon_singleton::pid_is_sky_cua_service(observed_peer_pid) {
            return Err(anyhow!(
                "freshly observed stale owner pid {observed_peer_pid} no longer identifies as sky-cua-service; refusing to signal"
            ));
        }
        // macOS verifies the exact generation observed on the health
        // connection, not just the pid: a recycled pid is never signalled.
        #[cfg(target_os = "macos")]
        let Some(generation) = self.verified_service_generation(observed)? else {
            return Ok(StaleOwnerTermination::GenerationChanged);
        };

        // Re-read immediately before signalling to fence a daemon generation
        // change between identity verification and SIGTERM.
        if crate::daemon_singleton::read_owner_pid(path)? != Some(observed_peer_pid) {
            return Ok(StaleOwnerTermination::GenerationChanged);
        }
        #[cfg(target_os = "macos")]
        if sky_cua_platform::process::darwin::process_generation(observed_peer_pid)
            != Some(generation)
        {
            return Ok(StaleOwnerTermination::GenerationChanged);
        }
        let result = unsafe { libc::kill(observed_peer_pid as libc::pid_t, libc::SIGTERM) };
        if result == 0 {
            return Ok(StaleOwnerTermination::Signalled);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(StaleOwnerTermination::Signalled)
        } else {
            Err(error.into())
        }
    }

    /// The observed generation when it is still running and still identifies
    /// as `sky-cua-service`; `None` when that generation has exited (its pid
    /// is gone or now names a later process).
    #[cfg(target_os = "macos")]
    fn verified_service_generation(&self, observed: PeerProcess) -> Result<Option<PeerGeneration>> {
        use crate::daemon_singleton::ServiceGenerationStatus;

        let Some(generation) = observed.generation else {
            return Err(stale_owner_without_exact_generation_error(self));
        };
        match crate::daemon_singleton::service_generation_status(&generation) {
            ServiceGenerationStatus::Running => Ok(Some(generation)),
            ServiceGenerationStatus::Exited => Ok(None),
            ServiceGenerationStatus::NotService => Err(anyhow!(
                "freshly observed stale owner pid {} no longer identifies as sky-cua-service; refusing to signal",
                observed.pid
            )),
        }
    }

    #[cfg(unix)]
    fn wait_for_singleton_release_before(&self, deadline: Instant) -> Result<()> {
        let Self::Unix(path) = self;
        loop {
            if singleton_lock_is_available(path)? {
                return Ok(());
            }
            if !sleep_before(deadline, STARTUP_POLL_INTERVAL) {
                return Err(anyhow!(
                    "timed out waiting for stale sky-cua-service singleton lock to release"
                ));
            }
        }
    }

    #[cfg(unix)]
    fn singleton_lock_is_available(&self) -> Result<bool> {
        let Self::Unix(path) = self;
        singleton_lock_is_available(path)
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaleOwnerTermination {
    Signalled,
    GenerationChanged,
}

#[cfg(all(unix, target_os = "linux"))]
fn stale_owner_without_exact_generation_error(endpoint: &ServiceEndpoint) -> anyhow::Error {
    anyhow!(
        "stale sky-cua-service on {endpoint} had no freshly verified peer pid; refusing replacement"
    )
}

#[cfg(all(unix, not(target_os = "linux")))]
fn stale_owner_without_exact_generation_error(endpoint: &ServiceEndpoint) -> anyhow::Error {
    anyhow!(
        "stale sky-cua-service on {endpoint} cannot be replaced safely on this Unix platform: the health connection does not expose an exact peer generation; refusing to signal a lock owner that may be a successor"
    )
}

#[cfg(unix)]
fn service_socket_path_for_launch_environment(
    launch_environment: &LaunchEnvironment,
    env: &Env,
) -> PathBuf {
    if env.var_os(SERVICE_SOCKET_PATH_ENV).is_some() {
        return service_socket_path_with_env(env);
    }

    if env
        .var_os("XDG_RUNTIME_DIR")
        .is_none_or(|value| value.is_empty())
        && let Some(runtime_dir) = launch_environment.repaired_desktop_var("XDG_RUNTIME_DIR")
    {
        return PathBuf::from(runtime_dir)
            .join("sky-cua")
            .join("service.sock");
    }

    service_socket_path_with_env(env)
}

#[cfg(target_os = "linux")]
fn connect_unix_before(path: &std::path::Path, deadline: Instant) -> Result<UnixStream> {
    use std::os::fd::AsRawFd;

    let path_bytes = path.as_os_str().as_bytes();
    if path_bytes.contains(&0) {
        return Err(anyhow!(
            "sky-cua-service socket path contains an interior NUL: {}",
            path.display()
        ));
    }

    let mut address = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    if path_bytes.len() >= address.sun_path.len() {
        return Err(anyhow!(
            "sky-cua-service socket path is too long: {}",
            path.display()
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    unsafe {
        std::ptr::copy_nonoverlapping(
            path_bytes.as_ptr(),
            address.sun_path.as_mut_ptr().cast::<u8>(),
            path_bytes.len(),
        );
    }
    let address_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1)
        as libc::socklen_t;

    let raw_fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw_fd < 0 {
        return Err(std::io::Error::last_os_error()).context("failed to create Unix socket");
    }
    let stream = unsafe { UnixStream::from_raw_fd(raw_fd) };
    let connected = unsafe {
        libc::connect(
            stream.as_raw_fd(),
            (&raw const address).cast::<libc::sockaddr>(),
            address_len,
        )
    };
    if connected != 0 {
        let error = std::io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(code) if code == libc::EINPROGRESS || code == libc::EAGAIN)
        {
            return Err(error).with_context(|| {
                format!(
                    "failed to connect to sky-cua-service socket {}",
                    path.display()
                )
            });
        }

        loop {
            let remaining = remaining_before(deadline, "Unix socket connect")?;
            let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut poll_fd = libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let poll_result = unsafe { libc::poll(&raw mut poll_fd, 1, timeout_ms) };
            if poll_result > 0 {
                break;
            }
            if poll_result == 0 {
                return Err(anyhow!(
                    "timed out connecting to sky-cua-service socket {}",
                    path.display()
                ));
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINTR) {
                return Err(error).context("failed while polling Unix socket connection");
            }
        }

        let mut socket_error = 0;
        let mut socket_error_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut socket_error).cast(),
                &raw mut socket_error_len,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error())
                .context("failed to inspect Unix socket connection result");
        }
        if socket_error != 0 {
            return Err(std::io::Error::from_raw_os_error(socket_error)).with_context(|| {
                format!(
                    "failed to connect to sky-cua-service socket {}",
                    path.display()
                )
            });
        }
    }

    stream
        .set_nonblocking(false)
        .context("failed to restore blocking mode on sky-cua-service socket")?;
    Ok(stream)
}

#[cfg(unix)]
fn singleton_lock_is_available(socket_path: &std::path::Path) -> Result<bool> {
    use std::os::unix::io::AsRawFd;

    let lock_path = crate::daemon_singleton::socket_lock_path(socket_path);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    loop {
        let result = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => return Ok(false),
            Some(libc::EINTR) => continue,
            _ => return Err(error.into()),
        }
    }
}

fn remaining_before(deadline: Instant, phase: &str) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| anyhow!("sky-cua-service startup deadline expired during {phase}"))
}

fn sleep_before(deadline: Instant, interval: Duration) -> bool {
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return false;
    };
    if remaining.is_zero() {
        return false;
    }
    thread::sleep(remaining.min(interval));
    Instant::now() < deadline
}

#[cfg(unix)]
fn stale_termination_deadline(startup_deadline: Instant, now: Instant) -> Instant {
    startup_deadline.min(now + STALE_SERVICE_TERMINATION_GRACE)
}

impl std::fmt::Display for ServiceEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(unix)]
            Self::Unix(path) => write!(formatter, "{}", path.display()),
            #[cfg(windows)]
            Self::Tcp(addr) => write!(formatter, "{addr}"),
        }
    }
}

/// Launch the configured read-only viewer once the isolated daemon is healthy.
/// The viewer is non-essential: a failure to start it logs a warning and never
/// fails the session. [`ViewerMode::None`] is a no-op inside `launch_viewer`.
#[cfg(unix)]
fn launch_isolated_viewer(handle: &IsolatedDesktopHandle, viewer: ViewerMode) {
    if let Err(error) = handle.launch_viewer(viewer) {
        tracing::warn!(
            %error,
            xpra_display = %handle.display(),
            "failed to launch the isolated desktop viewer (non-essential)"
        );
    }
}

fn configure_launch_environment_env(command: &mut Command, launch_environment: &LaunchEnvironment) {
    // Forward reconstructed desktop session env vars so the service can
    // initialize its platform backends even when the MCP host did not pass
    // them through.
    if launch_environment.detached_graphical_env() {
        let cleared_keys = GRAPHICAL_SESSION_ENV_KEYS
            .iter()
            .copied()
            .chain(std::iter::once("XAUTHORITY"))
            .collect::<Vec<_>>();
        for key in &cleared_keys {
            command.env_remove(key);
        }
        if let Ok(serialized) = serde_json::to_string(&cleared_keys) {
            command.env(CLIENT_CLEARED_SESSION_ENV_KEYS_ENV, serialized);
        }
    }
    for (key, value) in launch_environment.repaired_desktop_vars() {
        command.env(key, value);
    }
    if !launch_environment.repaired_desktop_vars().is_empty() {
        let repairs = launch_environment
            .repaired_desktop_vars()
            .iter()
            .map(|(key, value)| DoctorSessionEnvRepair {
                key: key.clone(),
                source: "client-launch".to_string(),
                value: Some(value.clone()),
            })
            .collect::<Vec<_>>();
        if let Ok(serialized) = serde_json::to_string(&repairs) {
            command.env(CLIENT_SESSION_ENV_REPAIRS_ENV, serialized);
        }
    }
}

#[derive(Debug)]
enum EitherStream {
    #[cfg(unix)]
    Unix(UnixStream),
    #[cfg(windows)]
    Tcp(TcpStream),
}

impl std::io::Read for EitherStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => stream.read(buf),
            #[cfg(windows)]
            Self::Tcp(stream) => stream.read(buf),
        }
    }
}

impl std::io::Write for EitherStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => stream.write(buf),
            #[cfg(windows)]
            Self::Tcp(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => stream.flush(),
            #[cfg(windows)]
            Self::Tcp(stream) => stream.flush(),
        }
    }
}

impl EitherStream {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => stream.set_read_timeout(timeout),
            #[cfg(windows)]
            Self::Tcp(stream) => stream.set_read_timeout(timeout),
        }
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => stream.set_write_timeout(timeout),
            #[cfg(windows)]
            Self::Tcp(stream) => stream.set_write_timeout(timeout),
        }
    }

    fn peer_process(&self) -> Option<PeerProcess> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Unix(stream) => unix_stream_peer_pid(stream).map(|pid| PeerProcess {
                pid,
                generation: None,
            }),
            #[cfg(target_os = "macos")]
            Self::Unix(stream) => unix_stream_peer_process(stream),
            #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
            Self::Unix(_stream) => None,
            #[cfg(windows)]
            Self::Tcp(_stream) => None,
        }
    }
}

/// The listening daemon behind `stream` and its exact generation.
///
/// `LOCAL_PEERPID` names the process that owned the listener when this
/// connection was queued. Its start time is read while the connection is
/// open, before the request is written: a reply on this stream then proves
/// that process was still alive after the read, so the recorded generation
/// is the daemon's own and not a later holder of a recycled pid.
#[cfg(target_os = "macos")]
fn unix_stream_peer_process(stream: &UnixStream) -> Option<PeerProcess> {
    use sky_cua_platform::process::darwin;

    let pid = darwin::local_peer_pid(stream)?;
    let generation = darwin::process_generation(pid)?;
    Some(PeerProcess {
        pid,
        generation: Some(generation),
    })
}

/// Why the daemon generation is older than the service binary this client
/// would launch, or `None` when it is not (or the binary cannot be inspected).
///
/// The rule: the daemon is stale when the binary's modification time is
/// later than the daemon's start and not later than now. A relink writes a
/// fresh modification time. A modification time in the future proves nothing
/// about the running daemon and would mark every replacement stale as well,
/// so the client could never converge on a healthy daemon; it is ignored
/// until the clock passes it.
///
/// Known miss: an install that preserves a modification time older than the
/// running daemon's start (for example `cp -p` or an archive extraction of an
/// older build) is not detected. Such an installer must restart the daemon
/// itself or write the binary with a fresh modification time.
///
/// The inode change time is deliberately not used: cargo re-clones
/// `target/<profile>/<bin>` from its deps output on invocations that do not
/// relink, which keeps the modification time but sets a new change time, so
/// merely running a cargo command would replace a daemon serving live
/// sessions.
#[cfg(target_os = "macos")]
fn service_binary_rebuilt_detail(
    service_path: &std::path::Path,
    generation: &PeerGeneration,
) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::metadata(service_path).ok()?;
    let changed_at_nanos = u64::try_from(metadata.mtime())
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(metadata.mtime_nsec()).ok()?)?;
    let now_micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_micros()).ok())?;
    if !binary_changed_after_start(changed_at_nanos, generation.started_at_micros, now_micros) {
        return None;
    }
    if crate::daemon_singleton::service_generation_status(generation)
        != crate::daemon_singleton::ServiceGenerationStatus::Running
    {
        return None;
    }
    Some(format!(
        "service binary {} modified at {} (unix ns) after daemon pid {} started at {} (unix us); the daemon runs an outdated build",
        service_path.display(),
        changed_at_nanos,
        generation.pid,
        generation.started_at_micros,
    ))
}

/// Whether a binary change at `changed_at_nanos` happened strictly after a
/// process start at `started_at_micros` and no later than `now_micros` (all
/// since the Unix epoch). The start time has microsecond resolution, so the
/// comparison is at that resolution: a change within the start microsecond
/// is not "after". A change dated after `now_micros` is not counted, because
/// it would also postdate every daemon started to replace this one.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn binary_changed_after_start(
    changed_at_nanos: u64,
    started_at_micros: u64,
    now_micros: u64,
) -> bool {
    let changed_at_micros = changed_at_nanos / 1_000;
    changed_at_micros > started_at_micros && changed_at_micros <= now_micros
}

#[cfg(target_os = "linux")]
fn unix_stream_peer_pid(stream: &UnixStream) -> Option<u32> {
    use std::mem::MaybeUninit;
    use std::os::unix::io::AsRawFd;

    let mut credentials = MaybeUninit::<libc::ucred>::uninit();
    let mut credentials_len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            credentials.as_mut_ptr().cast(),
            &mut credentials_len,
        )
    };
    if result != 0 || credentials_len < std::mem::size_of::<libc::ucred>() as libc::socklen_t {
        return None;
    }
    let credentials = unsafe { credentials.assume_init() };
    (credentials.pid > 1).then_some(credentials.pid as u32)
}

/// Which side of the request write a `perform_call_on_stream` failure occurred
/// on. This is orthogonal to [`is_stale_stream_error`] (which decides whether
/// a *cached* connection should be dropped): it decides whether a *request*
/// can be safely re-sent.
///
/// `BeforeWrite` failures (connect, timeout setup, serialize) provably precede
/// daemon receipt, so resending is always safe. Once the first write begins,
/// every failure is `AfterWrite`: `write_all` may have written a prefix, and a
/// failed newline write can still leave a complete JSON request that the
/// daemon parses at EOF. Read/parse failures are likewise after dispatch.
/// Resending after any of those failures is safe only for idempotent requests.
#[derive(Debug)]
enum CallFailure {
    BeforeWrite(anyhow::Error),
    AfterWrite(anyhow::Error),
}

impl std::fmt::Display for CallFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeWrite(error) | Self::AfterWrite(error) => write!(formatter, "{error}"),
        }
    }
}

// `CallFailure` wraps an already-fully-formatted `anyhow::Error`, so it has no
// separate `source()`; the wrapped message is everything callers need. This
// (plus `Send + Sync + 'static`, satisfied because `anyhow::Error` is) is
// enough for anyhow's blanket `From<E: std::error::Error + Send + Sync +
// 'static>` impl, which is what lets `?` convert a `CallFailure` into an
// `anyhow::Error` while remaining downcastable via `.chain()`.
impl std::error::Error for CallFailure {}

/// Closing stdin after the last request is valid. Only loss of the reader
/// on stdout means that the host can no longer receive our response.
#[cfg(target_os = "macos")]
fn output_closed(fd: std::os::fd::RawFd) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: the single initialized descriptor is live for this nonblocking poll.
    let ready = unsafe { libc::poll(&raw mut poll, 1, 0) };
    ready > 0 && poll.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

/// Whether a request that failed with `failure` should be retried (either on
/// a fresh connection after a stale cached stream, or via a full respawn).
///
/// Idempotent requests are always retried: repeating them cannot corrupt
/// observable state. Non-idempotent requests are retried only when `failure`
/// provably precedes daemon receipt (`BeforeWrite`) — an `AfterWrite` failure
/// means the daemon may already have executed the action, so blind-retrying
/// would risk double-executing a click, keystroke, launch, or other mutating
/// action.
fn should_retry(request: &ServiceRequest, failure: &CallFailure) -> bool {
    request.is_idempotent() || matches!(failure, CallFailure::BeforeWrite(_))
}

/// How long to wait for the service's reply to `request`.
fn health_supports_capabilities(health: &ServiceResponse, required: &[&str]) -> bool {
    matches!(
        health,
        ServiceResponse::Health {
            ok: true,
            protocol_version: sky_cua_platform::model::CUA_SERVICE_PROTOCOL_VERSION,
            capabilities,
            ..
        } if required.iter().all(|cap| capabilities.iter().any(|c| c == cap))
    )
}

fn read_timeout_for(request: &ServiceRequest) -> Duration {
    match request {
        ServiceRequest::LaunchInstalledApplication { .. } => LAUNCH_SERVICE_READ_TIMEOUT,
        _ => SERVICE_READ_TIMEOUT,
    }
}

/// Same gate as [`should_retry`], applied to an already-converted
/// `anyhow::Error` (the public `call_with_timeouts` boundary type). Recovers
/// the original [`CallFailure`] from the error chain; when none is found (the
/// error did not originate from `perform_call_on_stream` or the fresh
/// connect), falls back to idempotency alone — the conservative, safe
/// default for a failure of unknown stage.
fn should_retry_error(request: &ServiceRequest, error: &anyhow::Error) -> bool {
    match error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CallFailure>())
    {
        Some(failure) => should_retry(request, failure),
        None => request.is_idempotent(),
    }
}

/// Build the error returned for a non-retryable ambiguous failure on a
/// non-idempotent request. The wording is agent-facing: it tells the model to
/// re-observe current state rather than blindly repeating the action.
/// Wraps (rather than replaces) `error` via `.context()` so the original
/// `CallFailure` survives in the chain for any further inspection.
fn ambiguous_failure_error(error: anyhow::Error) -> anyhow::Error {
    let message = format!(
        "action may or may not have executed: response was lost after the request was sent \
         ({error}); not retrying a non-idempotent action — observe the current state before \
         repeating it"
    );
    error.context(message)
}

fn is_stale_stream_error(error: &anyhow::Error) -> bool {
    let error_string = error.to_string().to_lowercase();
    error_string.contains("broken pipe")
        || error_string.contains("connection refused")
        || error_string.contains("connection reset")
        || error_string.contains("connection closed before response")
        || error_string.contains("not connected")
        || error_string.contains("unexpected eof")
}

/// Whether a failure on a *cached* stream means the request should move to a
/// fresh connection.
///
/// Any failure before the write qualifies on every platform: nothing reached
/// the daemon, so a fresh connection is always safe. That is what covers
/// Darwin, which rejects `setsockopt(SO_RCVTIMEO/SO_SNDTIMEO)` with `EINVAL`
/// once the peer has closed, so a cached stream to an exited or replaced
/// daemon fails while setting timeouts instead of at the write.
fn cached_stream_is_dead(failure: &CallFailure) -> bool {
    is_stale_stream_failure(failure) || matches!(failure, CallFailure::BeforeWrite(_))
}

/// [`is_stale_stream_error`] applied to a [`CallFailure`], for the cached
/// -stream retry site (which sees the failure before it is converted to
/// `anyhow::Error`).
fn is_stale_stream_failure(failure: &CallFailure) -> bool {
    match failure {
        CallFailure::BeforeWrite(error) | CallFailure::AfterWrite(error) => {
            is_stale_stream_error(error)
        }
    }
}

#[derive(Debug)]
struct StaleStartupService {
    detail: String,
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "only Unix peers expose a process owner")
    )]
    owner: Option<PeerProcess>,
}

impl std::fmt::Display for StaleStartupService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "existing sky-cua-service is stale: {}",
            self.detail
        )
    }
}

impl std::error::Error for StaleStartupService {}

#[derive(Debug)]
struct SharedDaemonConflict {
    detail: String,
}

impl std::fmt::Display for SharedDaemonConflict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for SharedDaemonConflict {}

#[cfg(unix)]
#[derive(Debug)]
struct SharedDaemonGenerationConflict {
    current_owner: u32,
}

#[cfg(unix)]
impl std::fmt::Display for SharedDaemonGenerationConflict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "shared sky-cua-service remained incompatible after waiting for another lifecycle actor (current owner {}); that actor's generation was left running",
            self.current_owner
        )
    }
}

#[cfg(unix)]
impl std::error::Error for SharedDaemonGenerationConflict {}

fn is_stale_startup_health_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<StaleStartupService>().is_some()
}

#[cfg(target_os = "macos")]
fn installed_peer_matches(peer: &std::path::Path, service: &std::path::Path) -> bool {
    // Resolve aliases to this install. A separate copy (including an App
    // Translocation mount) is not the binary we monitor for replacement.
    peer == service
        || matches!((peer.canonicalize(), service.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn service_command(path: &std::path::Path) -> Command {
    #[cfg(target_os = "macos")]
    if path.ends_with(MACOS_SERVICE) {
        let app = path.ancestors().nth(3).expect("matched bundle layout");
        let mut command = Command::new("/usr/bin/open");
        command.args(["-n", "-g"]).arg(app).arg("--args");
        return command;
    }
    Command::new(path)
}

fn service_path(env: &Env) -> PathBuf {
    if let Some(path) = env.var_os("SKY_CUA_SERVICE_PATH") {
        return PathBuf::from(path);
    }
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(runtime) = exe_path.parent()
    {
        #[cfg(target_os = "macos")]
        if runtime.ends_with("runtimes/darwin-arm64")
            || runtime.join("Sky CUA Service.app").exists()
        {
            return runtime.join(MACOS_SERVICE);
        }
        let sibling = runtime.join(service_binary_name());
        if sibling.is_file() {
            return sibling;
        }
    }
    let repo_root = env
        .var_os("SKY_CUA_REPO_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    repo_root.join("bin").join(service_binary_name())
}

fn service_binary_name() -> &'static str {
    if cfg!(windows) {
        "sky-cua-service.exe"
    } else {
        "sky-cua-service"
    }
}

#[cfg(windows)]
fn resolve_service_tcp_addr(env: &Env) -> Result<String> {
    use std::net::TcpListener;

    if env
        .var_os(SERVICE_TCP_ADDR_ENV)
        .is_some_and(|value| !value.is_empty())
    {
        return Ok(service_tcp_addr_with_env(env));
    }

    let configured = service_tcp_addr_with_env(env);
    let bind_addr = configured
        .rsplit_once(':')
        .map(|(host, _)| format!("{host}:0"))
        .unwrap_or_else(|| "127.0.0.1:0".to_string());
    let listener = TcpListener::bind(&bind_addr)
        .with_context(|| format!("failed to reserve sky-cua-service TCP endpoint {bind_addr}"))?;
    let addr = listener
        .local_addr()
        .context("failed to read reserved sky-cua-service TCP endpoint")?
        .to_string();
    drop(listener);
    Ok(addr)
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;

    use sky_cua_platform::config::{BROWSER_CONTROL_MODE_ENV, MACHINE_CONFIG_PATH_ENV};
    use sky_cua_platform::{
        CLIENT_CLEARED_SESSION_ENV_KEYS_ENV, CLIENT_SESSION_ENV_REPAIRS_ENV,
        SERVICE_SOCKET_PATH_ENV,
    };

    use super::*;

    #[cfg(target_os = "macos")]
    mod macos_lifecycle;

    #[cfg(target_os = "macos")]
    #[test]
    fn mcp_cancellation_detects_a_lost_response_reader() {
        use std::os::fd::AsRawFd;
        let (reader, writer) = std::io::pipe().unwrap();
        assert!(!output_closed(writer.as_raw_fd()));
        drop(reader);
        crate::test_support::wait_for_close(|| output_closed(writer.as_raw_fd()));
    }

    #[test]
    fn binary_change_must_follow_process_start_at_microsecond_resolution() {
        let started_at_micros = 1_700_000_000_000_000;
        let now_micros = started_at_micros + 60_000_000;
        let same_microsecond = started_at_micros * 1_000 + 999;
        assert!(!binary_changed_after_start(
            same_microsecond,
            started_at_micros,
            now_micros
        ));
        assert!(!binary_changed_after_start(
            (started_at_micros - 1) * 1_000,
            started_at_micros,
            now_micros
        ));
        assert!(binary_changed_after_start(
            (started_at_micros + 1) * 1_000,
            started_at_micros,
            now_micros
        ));
    }

    #[test]
    fn a_future_dated_binary_change_is_not_a_rebuild_until_the_clock_reaches_it() {
        let started_at_micros = 1_700_000_000_000_000;
        let now_micros = started_at_micros + 60_000_000;
        let future_change_micros = now_micros + 3_600_000_000;
        assert!(!binary_changed_after_start(
            future_change_micros * 1_000,
            started_at_micros,
            now_micros
        ));
        // A daemon started to replace this one would be judged the same way,
        // so it is not rejected as stale either.
        assert!(!binary_changed_after_start(
            future_change_micros * 1_000,
            now_micros,
            now_micros + 1
        ));
        // Once the clock passes the timestamp, the older daemon is replaced
        // once and its replacement is current.
        assert!(binary_changed_after_start(
            future_change_micros * 1_000,
            started_at_micros,
            future_change_micros
        ));
        assert!(!binary_changed_after_start(
            future_change_micros * 1_000,
            future_change_micros,
            future_change_micros + 1
        ));
    }

    #[test]
    fn daemon_log_stem_is_derived_from_the_socket_file_stem() {
        let default_endpoint =
            ServiceEndpoint::Unix(PathBuf::from("/run/user/1000/sky-cua/service.sock"));
        assert_eq!(default_endpoint.daemon_log_stem(), "daemon-service");

        let isolated_endpoint = ServiceEndpoint::Unix(PathBuf::from(
            "/run/user/1000/sky-cua/service-isolated-100.sock",
        ));
        assert_eq!(
            isolated_endpoint.daemon_log_stem(),
            "daemon-service-isolated-100"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installed_peer_accepts_an_alias_but_not_another_copy() {
        let root = test_temp_dir("peer");
        let service = root.join(MACOS_SERVICE);
        fs::create_dir_all(service.parent().unwrap()).unwrap();
        fs::write(&service, b"app").unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let peer = service.canonicalize().unwrap();
        assert!(installed_peer_matches(&peer, &alias.join(MACOS_SERVICE)));
        let copy = root.join("copy").join(MACOS_SERVICE);
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::copy(&service, &copy).unwrap();
        assert!(!installed_peer_matches(&copy, &service));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_installed_service_uses_launch_services() {
        let root = PathBuf::from("/tmp/install with spaces");
        let command = service_command(&root.join(MACOS_SERVICE));
        assert_eq!(command.get_program(), "/usr/bin/open");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "-n",
                "-g",
                "/tmp/install with spaces/Sky CUA Service.app",
                "--args"
            ]
        );
        let dev = root.join("target/debug/sky-cua-service");
        assert_eq!(service_command(&dev).get_program(), dev.as_os_str());
    }

    #[test]
    fn unix_service_command_uses_client_socket_endpoint() {
        let socket_path = PathBuf::from("/tmp/sky-cua-test/service.sock");
        let endpoint = ServiceEndpoint::Unix(socket_path.clone());
        let mut command = Command::new("sky-cua-service");

        endpoint.configure_service_command(&mut command);

        assert_eq!(
            command
                .get_envs()
                .find(|(key, _)| *key == SERVICE_SOCKET_PATH_ENV)
                .and_then(|(_, value)| value),
            Some(socket_path.as_os_str())
        );
    }

    #[test]
    fn detached_launch_env_removes_stale_graphical_keys_before_repairs() {
        let launch_environment =
            LaunchEnvironment::from_repaired_desktop_vars_and_detached_for_tests(
                vec![
                    ("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string()),
                    ("DISPLAY".to_string(), ":0".to_string()),
                    (
                        "XAUTHORITY".to_string(),
                        "/run/user/1000/xpra/Xauthority".to_string(),
                    ),
                ],
                true,
            );
        let mut command = Command::new("sky-cua-service");

        configure_launch_environment_env(&mut command, &launch_environment);

        assert_eq!(command_env_value(&command, "WAYLAND_DISPLAY"), Some(None));
        assert_eq!(
            command_env_value(&command, "XAUTHORITY"),
            Some(Some(OsStr::new("/run/user/1000/xpra/Xauthority")))
        );
        assert_eq!(
            command_env_value(&command, "XDG_RUNTIME_DIR"),
            Some(Some(OsStr::new("/run/user/1000")))
        );
        assert_eq!(
            command_env_value(&command, "DISPLAY"),
            Some(Some(OsStr::new(":0")))
        );

        let raw_repairs = command_env_value(&command, CLIENT_SESSION_ENV_REPAIRS_ENV)
            .and_then(|value| value)
            .and_then(OsStr::to_str)
            .expect("client launch repairs should be serialized");
        let repairs = serde_json::from_str::<Vec<DoctorSessionEnvRepair>>(raw_repairs)
            .expect("client launch repairs should be valid JSON");
        assert_eq!(repairs.len(), 3);
        assert!(
            repairs
                .iter()
                .all(|repair| repair.source == "client-launch")
        );
        assert!(repairs.iter().any(|repair| {
            repair.key == "XDG_RUNTIME_DIR" && repair.value.as_deref() == Some("/run/user/1000")
        }));

        let raw_cleared = command_env_value(&command, CLIENT_CLEARED_SESSION_ENV_KEYS_ENV)
            .and_then(|value| value)
            .and_then(OsStr::to_str)
            .expect("client cleared keys should be serialized");
        let cleared =
            serde_json::from_str::<Vec<String>>(raw_cleared).expect("cleared keys should be JSON");
        assert!(cleared.iter().any(|key| key == "DISPLAY"));
        assert!(cleared.iter().any(|key| key == "WAYLAND_DISPLAY"));
        assert!(cleared.iter().any(|key| key == "XAUTHORITY"));
    }

    #[test]
    fn detached_launch_clears_inherited_xauthority_when_selected_display_has_none() {
        let launch_environment =
            LaunchEnvironment::from_repaired_desktop_vars_and_detached_for_tests(
                vec![("DISPLAY".to_string(), ":100".to_string())],
                true,
            );
        let mut command = Command::new("sky-cua-service");

        configure_launch_environment_env(&mut command, &launch_environment);

        assert_eq!(command_env_value(&command, "XAUTHORITY"), Some(None));
        assert_eq!(
            command_env_value(&command, "DISPLAY"),
            Some(Some(OsStr::new(":100")))
        );
    }

    #[test]
    fn unix_service_endpoint_uses_repaired_runtime_dir_before_cache_fallback() {
        let launch_environment = LaunchEnvironment::from_repaired_desktop_vars_for_tests(vec![(
            "XDG_RUNTIME_DIR".to_string(),
            "/run/user/1000".to_string(),
        )]);

        let endpoint = ServiceEndpoint::new(&launch_environment, &Env::empty())
            .expect("endpoint should resolve");

        match endpoint {
            ServiceEndpoint::Unix(path) => {
                assert_eq!(path, PathBuf::from("/run/user/1000/sky-cua/service.sock"));
            }
        }
    }

    #[test]
    fn unix_service_endpoint_treats_empty_runtime_dir_as_missing() {
        let env = Env::empty().with("XDG_RUNTIME_DIR", "");
        let launch_environment = LaunchEnvironment::from_repaired_desktop_vars_for_tests(vec![(
            "XDG_RUNTIME_DIR".to_string(),
            "/run/user/1000".to_string(),
        )]);

        let endpoint =
            ServiceEndpoint::new(&launch_environment, &env).expect("endpoint should resolve");

        match endpoint {
            ServiceEndpoint::Unix(path) => {
                assert_eq!(path, PathBuf::from("/run/user/1000/sky-cua/service.sock"));
            }
        }
    }

    #[test]
    fn unix_service_endpoint_preserves_explicit_socket_override() {
        let env = Env::empty().with(SERVICE_SOCKET_PATH_ENV, "/tmp/sky-cua-explicit.sock");
        let launch_environment = LaunchEnvironment::from_repaired_desktop_vars_for_tests(vec![(
            "XDG_RUNTIME_DIR".to_string(),
            "/run/user/1000".to_string(),
        )]);

        let endpoint =
            ServiceEndpoint::new(&launch_environment, &env).expect("endpoint should resolve");

        match endpoint {
            ServiceEndpoint::Unix(path) => {
                assert_eq!(path, PathBuf::from("/tmp/sky-cua-explicit.sock"));
            }
        }
    }

    #[test]
    fn closed_cached_connection_is_retryable() {
        let error = anyhow!("sky-cua-service connection closed before response");

        assert!(is_stale_stream_error(&error));
    }

    fn action_request() -> sky_cua_platform::ActionRequest {
        sky_cua_platform::ActionRequest {
            action: sky_cua_platform::ActionName::Click,
            appshot_id: None,
            snapshot_id: None,
            element_index: None,
            arguments: serde_json::json!({}),
            resolved_element: None,
            resolved_target_element: None,
            resolved_capture: None,
            resolved_focused_app: None,
            environment: None,
        }
    }

    #[test]
    fn idempotent_request_is_retried_after_an_after_write_failure() {
        let request = ServiceRequest::Health;
        let failure = CallFailure::AfterWrite(anyhow!("boom"));

        assert!(should_retry(&request, &failure));
    }

    #[test]
    fn execute_action_after_write_failure_is_not_retried() {
        let request = ServiceRequest::ExecuteAction {
            request: Box::new(action_request()),
        };
        let failure =
            CallFailure::AfterWrite(anyhow!("sky-cua-service connection closed before response"));

        assert!(!should_retry(&request, &failure));

        let error = ambiguous_failure_error(failure.into());
        assert!(
            error.to_string().contains("may or may not have executed"),
            "unexpected error message: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn mac_compact_map_negotiates_capability_and_refuses_older_daemons() {
        use sky_cua_platform::model::{
            CuaRequestContext, MAC_COMPACT_MAP_V1, MacCompactMapOptions, MacWindowTarget,
        };

        let dir = test_temp_dir("compact-map-negotiation");
        let socket = dir.join("service.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../sky-cua-platform/tests/fixtures/mac-compact-map-v1.json"
        ))
        .unwrap();
        let expected_response = fixture["response"].clone();

        let server = thread::spawn(move || {
            for supported in [true, false] {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                assert_eq!(
                    serde_json::from_str::<ServiceRequest>(&line).unwrap(),
                    ServiceRequest::Health
                );
                let capabilities = if supported {
                    vec![MAC_COMPACT_MAP_V1]
                } else {
                    vec!["mac.appshot"]
                };
                writeln!(
                    stream.get_mut(),
                    "{}",
                    serde_json::json!({
                        "type": "health",
                        "ok": true,
                        "service_socket": "test",
                        "capabilities": capabilities,
                        "protocol_version": 1,
                        "service_version": "0.1.0"
                    })
                )
                .unwrap();
                line.clear();
                stream.read_line(&mut line).unwrap();
                if supported {
                    let req: ServiceRequest = serde_json::from_str(&line).unwrap();
                    assert!(matches!(req, ServiceRequest::MacCompactMap { .. }));
                    writeln!(stream.get_mut(), "{expected_response}").unwrap();
                } else {
                    assert!(
                        line.is_empty(),
                        "older daemon without mac.compact_map.v1 must never receive the request"
                    );
                }
            }
        });

        let client = test_client(socket);
        let supported_reply = client
            .mac_compact_map(
                CuaRequestContext {
                    session_id: "overseer-1".to_string(),
                    turn_id: "map-1".to_string(),
                    appshot_id: None,
                    deadline_ms: None,
                },
                Some(MacWindowTarget {
                    window_id: "34".to_string(),
                    pid: 77,
                }),
                false,
                MacCompactMapOptions {
                    max_elements: Some(64),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            matches!(supported_reply, ServiceResponse::MacCompactMap { .. }),
            "unexpected reply from capable daemon: {supported_reply:?}"
        );

        let older_reply = client
            .mac_compact_map(
                CuaRequestContext {
                    session_id: "overseer-1".to_string(),
                    turn_id: "map-2".to_string(),
                    appshot_id: None,
                    deadline_ms: None,
                },
                None,
                true,
                MacCompactMapOptions::default(),
            )
            .unwrap();
        assert!(
            matches!(
                older_reply,
                ServiceResponse::Error { ref code, .. } if code == "SKY_CUA_CAPABILITY_MISSING"
            ),
            "expected SKY_CUA_CAPABILITY_MISSING on older daemon, got {older_reply:?}"
        );

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn mac_operator_session_negotiates_capability_and_refuses_older_daemons() {
        use sky_cua_platform::model::{
            CuaRequestContext, MAC_OPERATOR_SESSION_V1, MacWindowTarget, OperatorSessionAction,
            OperatorSessionMode,
        };

        let dir = test_temp_dir("operator-session-negotiation");
        let socket = dir.join("service.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../sky-cua-platform/tests/fixtures/mac-operator-session-v1.json"
        ))
        .unwrap();
        let expected_response = fixture["open_response"].clone();

        let server = thread::spawn(move || {
            for supported in [true, false] {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                assert_eq!(
                    serde_json::from_str::<ServiceRequest>(&line).unwrap(),
                    ServiceRequest::Health
                );
                let capabilities = if supported {
                    vec![MAC_OPERATOR_SESSION_V1]
                } else {
                    vec!["mac.appshot"]
                };
                writeln!(
                    stream.get_mut(),
                    "{}",
                    serde_json::json!({
                        "type": "health",
                        "ok": true,
                        "service_socket": "test",
                        "capabilities": capabilities,
                        "protocol_version": 1,
                        "service_version": "0.1.0"
                    })
                )
                .unwrap();
                line.clear();
                stream.read_line(&mut line).unwrap();
                if supported {
                    let req: ServiceRequest = serde_json::from_str(&line).unwrap();
                    assert!(matches!(req, ServiceRequest::MacOperatorSession { .. }));
                    writeln!(stream.get_mut(), "{expected_response}").unwrap();
                } else {
                    assert!(
                        line.is_empty(),
                        "older daemon without mac.operator_session.v1 must never receive the request"
                    );
                }
            }
        });

        let client = test_client(socket);
        let ctx = CuaRequestContext {
            session_id: "s".to_string(),
            turn_id: "t-open".to_string(),
            appshot_id: None,
            deadline_ms: None,
        };
        let open_action = OperatorSessionAction::Open {
            target: Some(MacWindowTarget {
                window_id: "34".to_string(),
                pid: 77,
            }),
            frontmost: false,
            mode: OperatorSessionMode::Full,
            ttl_ms: Some(60_000),
            wait_ms: Some(2_000),
            include_controls: true,
        };

        let supported_reply = client
            .mac_operator_session(ctx.clone(), open_action.clone())
            .unwrap();
        assert!(
            matches!(supported_reply, ServiceResponse::MacOperatorSession { .. }),
            "unexpected reply from capable daemon: {supported_reply:?}"
        );

        let older_reply = client.mac_operator_session(ctx, open_action).unwrap();
        assert!(
            matches!(
                older_reply,
                ServiceResponse::Error { ref code, .. } if code == "SKY_CUA_CAPABILITY_MISSING"
            ),
            "expected SKY_CUA_CAPABILITY_MISSING on older daemon, got {older_reply:?}"
        );

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn mac_guidance_negotiates_only_guidance_capability_and_refuses_older_daemons() {
        use sky_cua_platform::model::{
            CuaRequestContext, MAC_GUIDANCE_V1, MacGuidanceAction, MacGuidanceCaptureProtection,
            MacGuidanceHostState, MacGuidanceOp, MacGuidanceResult, MacGuidanceTiming,
        };

        let dir = test_temp_dir("guidance-negotiation");
        let socket = dir.join("service.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let ctx = CuaRequestContext {
            session_id: "s".to_string(),
            turn_id: "t-open".to_string(),
            appshot_id: None,
            deadline_ms: None,
        };
        let open_action = MacGuidanceAction::Open {
            idle_ttl_ms: Some(60_000),
        };
        let expected_response = serde_json::to_value(ServiceResponse::MacGuidance {
            session_id: ctx.session_id.clone(),
            turn_id: ctx.turn_id.clone(),
            result: Box::new(MacGuidanceResult {
                op: MacGuidanceOp::Open,
                accepted: true,
                session_id: Some("0123456789abcdef0123456789abcdef".to_string()),
                caller_token: Some("tok".to_string()),
                generation: Some(1),
                capabilities: None,
                capture_protection: MacGuidanceCaptureProtection::WindowServerExclusion,
                host: MacGuidanceHostState::default(),
                marks: Vec::new(),
                timing: MacGuidanceTiming::default(),
                diagnostics: Vec::new(),
            }),
        })
        .unwrap();
        let expected_action = open_action.clone();

        let server = thread::spawn(move || {
            for supported in [true, false] {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                assert_eq!(
                    serde_json::from_str::<ServiceRequest>(&line).unwrap(),
                    ServiceRequest::Health
                );
                // A guide-only daemon advertises nothing but guidance; an
                // older daemon advertises every input grant except guidance.
                let capabilities = if supported {
                    vec![MAC_GUIDANCE_V1]
                } else {
                    vec![
                        "mac.appshot",
                        "mac.press",
                        "turn.cancel",
                        "mac.effect.v1",
                        "mac.operator_session.v1",
                    ]
                };
                writeln!(
                    stream.get_mut(),
                    "{}",
                    serde_json::json!({
                        "type": "health",
                        "ok": true,
                        "service_socket": "test",
                        "capabilities": capabilities,
                        "protocol_version": 1,
                        "service_version": "0.1.0"
                    })
                )
                .unwrap();
                line.clear();
                stream.read_line(&mut line).unwrap();
                if supported {
                    let req: ServiceRequest = serde_json::from_str(&line).unwrap();
                    let ServiceRequest::MacGuidance { action, .. } = req else {
                        panic!("expected MacGuidance request, got {req:?}");
                    };
                    assert_eq!(*action, expected_action);
                    writeln!(stream.get_mut(), "{expected_response}").unwrap();
                } else {
                    assert!(
                        line.is_empty(),
                        "older daemon without mac.guidance.v1 must never receive the request"
                    );
                }
            }
        });

        let client = test_client(socket);
        let supported_reply = client
            .mac_guidance(ctx.clone(), open_action.clone())
            .unwrap();
        let ServiceResponse::MacGuidance { result, .. } = &supported_reply else {
            panic!("unexpected reply from capable daemon: {supported_reply:?}");
        };
        assert_eq!(result.caller_token.as_deref(), Some("tok"));

        let older_reply = client.mac_guidance(ctx, open_action).unwrap();
        assert!(
            matches!(
                older_reply,
                ServiceResponse::Error { ref code, ref message, .. }
                    if code == "SKY_CUA_CAPABILITY_MISSING" && message.contains(MAC_GUIDANCE_V1)
            ),
            "expected SKY_CUA_CAPABILITY_MISSING naming mac.guidance.v1, got {older_reply:?}"
        );

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn background_only_checks_the_dispatch_peer_again_on_each_socket() {
        use sky_cua_platform::model::MAC_BACKGROUND_ONLY_V1;
        let dir = test_temp_dir("background");
        let socket = dir.join("service.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            for supported in [true, false] {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                assert_eq!(
                    serde_json::from_str::<ServiceRequest>(&line).unwrap(),
                    ServiceRequest::Health
                );
                let capabilities = if supported {
                    vec![MAC_BACKGROUND_ONLY_V1]
                } else {
                    vec![]
                };
                writeln!(stream.get_mut(), "{}", serde_json::json!({
                    "type":"health","ok":true,"service_socket":"test","capabilities":capabilities,
                    "protocol_version":1,"service_version":"0.1.0"
                })).unwrap();
                line.clear();
                stream.read_line(&mut line).unwrap();
                if supported {
                    assert!(matches!(
                        serde_json::from_str::<ServiceRequest>(&line).unwrap(),
                        ServiceRequest::McpAction {
                            background_only: true,
                            ..
                        }
                    ));
                    // A lost reply is ambiguous, even on a negotiated connection.
                } else {
                    assert!(line.is_empty(), "old peer received input");
                }
            }
        });
        let client = test_client(socket);
        for expected in ["CuaActionOutcomeUnknown", "SKY_CUA_CAPABILITY_MISSING"] {
            let result = client
                .call_mcp_action(
                    &ServiceRequest::McpAction {
                        background_only: true,
                        request: Box::new(action_request()),
                    },
                    Arc::default(),
                    &[MAC_BACKGROUND_ONLY_V1],
                )
                .unwrap();
            assert!(matches!(result, ServiceResponse::Error {code, retry, ..}
                if code == expected && retry.as_deref() == Some("never")));
        }
        server.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn mcp_cancellation_lost_reply_is_unknown_and_never_replayed() {
        let dir = test_temp_dir("lost-reply");
        let socket = dir.join("service.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            assert!(matches!(
                serde_json::from_str::<ServiceRequest>(&line).unwrap(),
                ServiceRequest::McpAction { .. }
            ));
            listener
        });
        let result = test_client(socket)
            .call_mcp_action(
                &ServiceRequest::McpAction {
                    background_only: false,
                    request: Box::new(action_request()),
                },
                Arc::default(),
                &[],
            )
            .unwrap();
        assert!(matches!(result, ServiceResponse::Error {code, retry, ..}
            if code == "CuaActionOutcomeUnknown" && retry.as_deref() == Some("never")));
        let listener = server.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn execute_action_before_write_failure_is_retried() {
        let request = ServiceRequest::ExecuteAction {
            request: Box::new(action_request()),
        };
        let failure = CallFailure::BeforeWrite(anyhow!(
            "failed to connect to sky-cua-service socket: connection refused"
        ));

        assert!(should_retry(&request, &failure));
    }

    #[test]
    fn any_request_write_failure_is_ambiguous_for_mutations() {
        let request = ServiceRequest::ExecuteAction {
            request: Box::new(action_request()),
        };

        // A failed payload/newline/flush write can leave a complete JSON frame
        // readable at EOF. The transport must classify every such failure as
        // after-dispatch instead of replaying a mutation on a fresh socket.
        let failure = CallFailure::AfterWrite(anyhow!("request write failed"));
        assert!(!should_retry(&request, &failure));
        assert!(should_retry(&ServiceRequest::Health, &failure));
    }

    #[test]
    fn browser_click_is_non_idempotent_but_browser_status_is_idempotent() {
        let click = ServiceRequest::Browser {
            identity: None,
            context: None,
            request: sky_cua_platform::BrowserRequest::Click {
                target: Some(sky_cua_platform::BrowserTargetKind::UserChrome),
                tab_id: "123".to_string(),
                x: 10.0,
                y: 10.0,
                appshot_id: None,
            },
        };
        let status = ServiceRequest::Browser {
            request: sky_cua_platform::BrowserRequest::Status,
            identity: None,
            context: None,
        };
        let after_write = CallFailure::AfterWrite(anyhow!("boom"));

        assert!(!should_retry(&click, &after_write));
        assert!(should_retry(&status, &after_write));
    }

    #[test]
    fn cached_stream_failure_before_the_write_moves_to_a_fresh_connection() {
        // Darwin's `EINVAL` from setting a timeout on a closed-peer stream.
        assert!(cached_stream_is_dead(&CallFailure::BeforeWrite(anyhow!(
            "failed to set a read timeout: Invalid argument (os error 22)"
        ))));
        assert!(cached_stream_is_dead(&CallFailure::AfterWrite(anyhow!(
            "Broken pipe (os error 32)"
        ))));
        // After the write only a recognised dead-connection error qualifies.
        assert!(!cached_stream_is_dead(&CallFailure::AfterWrite(anyhow!(
            "invalid type: map, expected a string"
        ))));
    }

    #[test]
    fn an_installed_application_launch_outwaits_the_service_stages() {
        let launch = ServiceRequest::LaunchInstalledApplication {
            bundle_id: "com.example.app".into(),
        };
        assert_eq!(read_timeout_for(&launch), LAUNCH_SERVICE_READ_TIMEOUT);
        // Lane, Launch Services, window wait and grace, capture, closing reads,
        // and the session resets after the window, capture and closing reads.
        let stages = Duration::from_secs(10 + 15 + 15 + 50 + 5 + 3 * 5);
        assert!(read_timeout_for(&launch) > stages);
        assert_eq!(
            read_timeout_for(&ServiceRequest::Health),
            SERVICE_READ_TIMEOUT
        );
    }

    #[test]
    fn should_retry_error_recovers_call_failure_stage_from_the_error_chain() {
        let request = ServiceRequest::ExecuteAction {
            request: Box::new(action_request()),
        };
        let after_write_error: anyhow::Error =
            CallFailure::AfterWrite(anyhow!("connection closed before response")).into();
        let before_write_error: anyhow::Error =
            CallFailure::BeforeWrite(anyhow!("connection refused")).into();

        assert!(!should_retry_error(&request, &after_write_error));
        assert!(should_retry_error(&request, &before_write_error));
    }

    #[test]
    fn startup_health_stale_error_is_typed() {
        let error = anyhow!(StaleStartupService {
            detail: "DISPLAY".to_string(),
            owner: Some(PeerProcess {
                pid: 4242,
                generation: None,
            }),
        });

        assert!(is_stale_startup_health_error(&error));
        assert_eq!(
            error
                .downcast_ref::<StaleStartupService>()
                .and_then(|error| error.owner)
                .map(|owner| owner.pid),
            Some(4242)
        );
    }

    #[test]
    fn browser_control_health_requires_browse() {
        use PlatformBrowserControlMode::Browse;
        assert!(ensure_browser_control_mode_compatible(Browse, Some(Browse)).is_ok());
        assert!(ensure_browser_control_mode_compatible(Browse, None).is_err());
    }

    #[test]
    fn health_capabilities_report_the_daemon_browser_control_mode() {
        let response = ServiceResponse::Health {
            ok: true,
            service_socket: "/tmp/sky-cua/service.sock".to_owned(),
            protocol_version: 1,
            service_version: "0.1.0".to_owned(),
            capabilities: vec![sky_cua_platform::model::browser_control_mode_capability(
                PlatformBrowserControlMode::Browse,
            )],
            desktop_env: Default::default(),
            browser_env: Default::default(),
        };
        assert_eq!(
            reported_browser_control_mode(&response),
            Some(PlatformBrowserControlMode::Browse)
        );
    }

    #[test]
    fn startup_deadline_fits_the_mcp_startup_window() {
        assert!(STARTUP_DEADLINE >= Duration::from_secs(20));
        assert!(STARTUP_DEADLINE < Duration::from_secs(30));
    }

    #[test]
    fn stale_owner_change_is_fenced_before_signal() {
        let temp_dir = test_temp_dir("owner-fence");
        let socket_path = temp_dir.join("service.sock");
        fs::write(
            crate::daemon_singleton::socket_lock_path(&socket_path),
            format!("{}\n", std::process::id()),
        )
        .expect("write changed owner");
        let endpoint = ServiceEndpoint::Unix(socket_path);

        let outcome = endpoint
            .terminate_fresh_stale_owner(PeerProcess {
                pid: std::process::id().saturating_add(1),
                generation: None,
            })
            .expect("changed owner is a lifecycle race, not a termination failure");

        assert_eq!(outcome, StaleOwnerTermination::GenerationChanged);
        let _ = fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn owner_change_is_reprobed_and_healthy_successor_wins() {
        let temp_dir = test_temp_dir("owner-race-successor");
        let socket_path = temp_dir.join("service.sock");
        fs::write(
            crate::daemon_singleton::socket_lock_path(&socket_path),
            format!("{}\n", std::process::id().saturating_add(1)),
        )
        .expect("write successor owner");
        let mut successor_desktop_env = HealthEnv::new();
        successor_desktop_env.insert("DISPLAY".to_string(), ":test".to_string());
        // A pre-control-plane service lacks a mode on every platform.
        let successor_browser_env = browser_health_paths(&browse_env());
        let server = spawn_health_sequence(
            socket_path.clone(),
            vec![
                ("no-mode".into(), Default::default(), Default::default()),
                (
                    sky_cua_platform::model::browser_control_mode_capability(
                        PlatformBrowserControlMode::Browse,
                    ),
                    successor_desktop_env,
                    successor_browser_env,
                ),
            ],
        );
        let client = test_client(socket_path);
        let launch_environment =
            LaunchEnvironment::from_repaired_desktop_vars_and_detached_for_tests(
                vec![("DISPLAY".to_string(), ":test".to_string())],
                true,
            );

        client
            .ensure_service_healthy(&launch_environment, Instant::now() + Duration::from_secs(3))
            .expect("healthy successor should win after owner race");

        assert!(client.child.lock().expect("child mutex").is_none());
        server.join().expect("health server should stop");
        let _ = fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn waiter_leaves_new_incompatible_generation_running() {
        if let Some(socket_path) = std::env::var_os("SKY_CUA_STALE_SERVER_SOCKET") {
            run_stale_test_server(
                PathBuf::from(socket_path),
                PathBuf::from(
                    std::env::var_os("SKY_CUA_STALE_SERVER_READY")
                        .expect("stale server ready path"),
                ),
                PathBuf::from(
                    std::env::var_os("SKY_CUA_STALE_SERVER_OBSERVED")
                        .expect("stale server observed path"),
                ),
                std::env::var("SKY_CUA_STALE_SERVER_MARK_ON_ACCEPT")
                    .expect("stale server mark count")
                    .parse()
                    .expect("numeric stale server mark count"),
            );
            return;
        }

        let temp_dir = test_temp_dir("waiter-generation-fence");
        let socket_path = temp_dir.join("service.sock");
        let lease = crate::daemon_singleton::LifecycleLease::try_acquire(&socket_path)
            .expect("lease attempt")
            .expect("hold lifecycle lease");
        let ready_a = temp_dir.join("ready-a");
        let observed_a = temp_dir.join("observed-a");
        let mut owner_a = spawn_stale_server_helper(&socket_path, &ready_a, &observed_a, 2);
        wait_for_test_path(&ready_a, Duration::from_secs(2));

        let client = test_client(socket_path.clone());
        let launch_environment =
            LaunchEnvironment::from_repaired_desktop_vars_and_detached_for_tests(
                vec![("DISPLAY".to_string(), ":required".to_string())],
                true,
            );
        let waiter = thread::spawn(move || {
            client.ensure_service_healthy(
                &launch_environment,
                Instant::now() + Duration::from_secs(5),
            )
        });
        wait_for_test_path(&observed_a, Duration::from_secs(2));

        owner_a.kill().expect("stop first stale owner");
        owner_a.wait().expect("reap first stale owner");
        let _ = fs::remove_file(&socket_path);
        let ready_b = temp_dir.join("ready-b");
        let observed_b = temp_dir.join("observed-b");
        let mut owner_b = spawn_stale_server_helper(&socket_path, &ready_b, &observed_b, 1);
        wait_for_test_path(&ready_b, Duration::from_secs(2));
        wait_for_test_path(&observed_b, Duration::from_secs(2));
        drop(lease);

        let error = waiter
            .join()
            .expect("waiter thread should not panic")
            .expect_err("waiter must not replace the new incompatible generation");
        assert!(
            error
                .downcast_ref::<SharedDaemonGenerationConflict>()
                .is_some()
        );
        assert!(
            owner_b.try_wait().expect("inspect second owner").is_none(),
            "new incompatible owner was signalled"
        );
        owner_b.kill().expect("stop second stale owner");
        owner_b.wait().expect("reap second stale owner");
        let _ = fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn stale_termination_grace_is_bounded_by_phase_and_startup_deadlines() {
        let now = Instant::now();
        let long_startup_deadline = now + Duration::from_secs(20);
        let grace = stale_termination_deadline(long_startup_deadline, now);
        assert!(grace <= long_startup_deadline);
        assert!(grace.duration_since(now) <= STALE_SERVICE_TERMINATION_GRACE);

        let short_startup_deadline = now + Duration::from_millis(100);
        assert_eq!(
            stale_termination_deadline(short_startup_deadline, now),
            short_startup_deadline
        );
    }

    #[test]
    fn transient_refused_socket_waiter_converges_to_winner() {
        let temp_dir = test_temp_dir("transient-refused");
        let socket_path = temp_dir.join("service.sock");
        let stale_listener = UnixListener::bind(&socket_path).expect("bind stale socket");
        drop(stale_listener);
        let lease = crate::daemon_singleton::LifecycleLease::try_acquire(&socket_path)
            .expect("lease attempt")
            .expect("hold lifecycle lease");
        let client = test_client(socket_path.clone());
        let launch_environment = test_launch_environment();
        let waiter = thread::spawn(move || {
            client.ensure_service_healthy(
                &launch_environment,
                Instant::now() + Duration::from_secs(3),
            )
        });

        thread::sleep(Duration::from_millis(300));
        fs::remove_file(&socket_path).expect("remove refused socket");
        let server =
            spawn_health_server(socket_path.clone(), PlatformBrowserControlMode::Browse, 1);
        waiter
            .join()
            .expect("waiter thread should not panic")
            .expect("waiter should converge through fresh connects");
        server.join().expect("health server should stop");
        drop(lease);
        let _ = fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn persistent_browser_conflict_neither_signals_nor_spawns() {
        let temp_dir = test_temp_dir("browser-conflict");
        let socket_path = temp_dir.join("service.sock");
        let server = spawn_health_sequence(
            socket_path.clone(),
            vec![(
                "browser_control.mode=unsupported".into(),
                Default::default(),
                Default::default(),
            )],
        );
        let client = test_client(socket_path);

        let error = client
            .ensure_service_healthy(
                &test_launch_environment(),
                Instant::now() + Duration::from_secs(3),
            )
            .expect_err("persistent browser daemon conflict must fail closed");

        assert!(error.downcast_ref::<SharedDaemonConflict>().is_some());
        assert!(client.child.lock().expect("child mutex").is_none());
        server.join().expect("health server should stop");
        let _ = fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn concurrent_cold_start_converges_to_one_spawned_daemon() {
        if let Some(socket_path) = std::env::var_os("SKY_CUA_COLD_START_HELPER_SOCKET") {
            let ready_path = PathBuf::from(
                std::env::var_os("SKY_CUA_COLD_START_HELPER_READY")
                    .expect("cold-start helper ready path"),
            );
            let release_path = PathBuf::from(
                std::env::var_os("SKY_CUA_COLD_START_HELPER_RELEASE")
                    .expect("cold-start helper release path"),
            );
            fs::write(&ready_path, b"ready").expect("announce cold-start helper readiness");
            wait_for_test_path(&release_path, Duration::from_secs(5));
            let service_path = std::env::var_os("SKY_CUA_COLD_START_HELPER_SERVICE")
                .expect("cold-start helper service path");
            let client = ServiceClient {
                env: browse_env().with("SKY_CUA_SERVICE_PATH", service_path),
                ..test_client(PathBuf::from(socket_path))
            };
            client
                .ensure_service_healthy(
                    &test_launch_environment(),
                    Instant::now() + Duration::from_secs(5),
                )
                .expect("independent client should converge");
            return;
        }

        let temp_dir = test_temp_dir("concurrent-cold-start");
        let service_script = temp_dir.join("sky-cua-service");
        let socket_path = temp_dir.join("service.sock");
        let spawn_count_path = temp_dir.join("spawn-count");
        let release_path = temp_dir.join("release");
        write_fake_service(&service_script, &browse_env(), Some(&spawn_count_path));

        let ready_paths = [temp_dir.join("ready-0"), temp_dir.join("ready-1")];
        let clients = ready_paths
            .iter()
            .map(|ready_path| {
                spawn_cold_start_helper(&service_script, &socket_path, ready_path, &release_path)
            })
            .collect::<Vec<_>>();
        for ready_path in &ready_paths {
            wait_for_test_path(ready_path, Duration::from_secs(2));
        }
        fs::write(&release_path, b"go").expect("release cold-start helpers");
        for client in clients {
            let output = client
                .wait_with_output()
                .expect("wait for independent client");
            assert!(
                output.status.success(),
                "independent client failed to converge: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        assert_eq!(
            fs::read_to_string(&spawn_count_path)
                .expect("read spawn count")
                .lines()
                .count(),
            1
        );
        if let Some(owner_pid) =
            crate::daemon_singleton::read_owner_pid(&socket_path).expect("read fake daemon owner")
        {
            let result = unsafe { libc::kill(owner_pid as libc::pid_t, libc::SIGTERM) };
            assert_eq!(result, 0, "terminate fake daemon");
        }
        let _ = fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn respawns_service_after_child_exits() {
        let temp_dir = test_temp_dir("respawn");
        let service_script = temp_dir.join("fake-sky-cua-service");
        let socket_path = temp_dir.join("service.sock");
        // The spawned daemon inherits the real session, so the client must see it too.
        let env = Env::process()
            .without("SKY_CUA_BROWSER")
            .with(MACHINE_CONFIG_PATH_ENV, TEST_CONFIG_PATH)
            .with(BROWSER_CONTROL_MODE_ENV, "browse")
            .with("SKY_CUA_SERVICE_PATH", &service_script)
            .with(SERVICE_SOCKET_PATH_ENV, &socket_path)
            .with("XDG_STATE_HOME", &temp_dir);
        write_fake_service(&service_script, &env, None);

        let result = run_respawn_test(env);

        let _ = fs::remove_dir_all(&temp_dir);

        result.expect("service client should respawn exited child");
    }

    fn run_respawn_test(env: Env) -> Result<()> {
        let client = ServiceClient::connect_or_spawn_with_env(env, None)?;
        let first_child_id = child_id(&client)?;
        anyhow::ensure!(
            matches!(
                client.call(&ServiceRequest::Health)?,
                ServiceResponse::Health { ok: true, .. }
            ),
            "initial health call did not return ok"
        );

        terminate_child(&client)?;
        anyhow::ensure!(
            matches!(
                client.call(&ServiceRequest::Health)?,
                ServiceResponse::Health { ok: true, .. }
            ),
            "respawned health call did not return ok"
        );
        let second_child_id = child_id(&client)?;
        anyhow::ensure!(
            first_child_id != second_child_id,
            "service child id did not change after respawn"
        );
        terminate_child(&client)?;
        Ok(())
    }

    fn test_temp_dir(stem: &str) -> PathBuf {
        // Kept short: macOS per-user temp dirs are ~50 bytes deep and a Unix
        // socket path must fit in 104 bytes including its terminator.
        let thread_id = format!("{:?}", thread::current().id());
        let thread_number = thread_id
            .trim_start_matches("ThreadId(")
            .trim_end_matches(')');
        let path =
            std::env::temp_dir().join(format!("sc-{stem}-{}-{thread_number}", std::process::id(),));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test temp dir");
        path
    }

    fn test_launch_environment() -> LaunchEnvironment {
        LaunchEnvironment::from_repaired_desktop_vars_and_detached_for_tests(Vec::new(), true)
    }

    const TEST_CONFIG_PATH: &str = "/current/config.toml";

    fn browse_env() -> Env {
        Env::empty()
            .with(MACHINE_CONFIG_PATH_ENV, TEST_CONFIG_PATH)
            .with(BROWSER_CONTROL_MODE_ENV, "browse")
    }

    fn browser_health_paths(env: &Env) -> HealthEnv {
        sky_cua_platform::config::browser_health_paths_with_env(None, env).unwrap()
    }

    fn test_client(socket_path: PathBuf) -> ServiceClient {
        ServiceClient {
            endpoint: ServiceEndpoint::Unix(socket_path),
            env: browse_env(),
            child: Arc::new(Mutex::new(None)),
            cached_stream: Arc::new(Mutex::new(None)),
            isolated: None,
            isolated_lifecycle: Lifecycle::Persistent,
        }
    }

    type HealthEnv = std::collections::BTreeMap<String, String>;

    fn spawn_health_server(
        socket_path: PathBuf,
        mode: PlatformBrowserControlMode,
        requests: usize,
    ) -> thread::JoinHandle<()> {
        spawn_health_sequence(
            socket_path,
            vec![
                (
                    sky_cua_platform::model::browser_control_mode_capability(mode),
                    Default::default(),
                    browser_health_paths(&browse_env())
                );
                requests
            ],
        )
    }

    fn spawn_health_sequence(
        socket_path: PathBuf,
        responses: Vec<(String, HealthEnv, HealthEnv)>,
    ) -> thread::JoinHandle<()> {
        let listener = UnixListener::bind(&socket_path).expect("bind health server");
        thread::spawn(move || {
            for (mode, desktop_env, browser_env) in responses {
                let (mut stream, _) = listener.accept().expect("accept health request");
                let mut request = String::new();
                BufReader::new(stream.try_clone().expect("clone health stream"))
                    .read_line(&mut request)
                    .expect("read health request");
                let response = ServiceResponse::Health {
                    ok: true,
                    service_socket: socket_path.display().to_string(),
                    protocol_version: 1,
                    service_version: "test".to_string(),
                    capabilities: vec![mode],
                    desktop_env,
                    browser_env,
                };
                serde_json::to_writer(&mut stream, &response).expect("write health response");
                stream.write_all(b"\n").expect("terminate health response");
            }
        })
    }

    fn spawn_cold_start_helper(
        service_path: &std::path::Path,
        socket_path: &std::path::Path,
        ready_path: &std::path::Path,
        release_path: &std::path::Path,
    ) -> Child {
        Command::new(std::env::current_exe().expect("current test exe"))
            .args([
                "--exact",
                "service_launcher::tests::concurrent_cold_start_converges_to_one_spawned_daemon",
            ])
            .env("SKY_CUA_COLD_START_HELPER_SERVICE", service_path)
            .env("SKY_CUA_COLD_START_HELPER_SOCKET", socket_path)
            .env("SKY_CUA_COLD_START_HELPER_READY", ready_path)
            .env("SKY_CUA_COLD_START_HELPER_RELEASE", release_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn independent cold-start client")
    }

    fn spawn_stale_server_helper(
        socket_path: &std::path::Path,
        ready_path: &std::path::Path,
        observed_path: &std::path::Path,
        mark_on_accept: usize,
    ) -> Child {
        Command::new(std::env::current_exe().expect("current test exe"))
            .args([
                "--exact",
                "service_launcher::tests::waiter_leaves_new_incompatible_generation_running",
            ])
            .env("SKY_CUA_STALE_SERVER_SOCKET", socket_path)
            .env("SKY_CUA_STALE_SERVER_READY", ready_path)
            .env("SKY_CUA_STALE_SERVER_OBSERVED", observed_path)
            .env(
                "SKY_CUA_STALE_SERVER_MARK_ON_ACCEPT",
                mark_on_accept.to_string(),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stale owner helper")
    }

    fn run_stale_test_server(
        socket_path: PathBuf,
        ready_path: PathBuf,
        observed_path: PathBuf,
        mark_on_accept: usize,
    ) {
        let _ = fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).expect("bind stale owner socket");
        fs::write(ready_path, b"ready").expect("announce stale owner readiness");
        for (index, stream) in listener.incoming().enumerate() {
            let mut stream = stream.expect("accept stale health request");
            if index + 1 == mark_on_accept {
                fs::write(&observed_path, b"observed").expect("record stale health observation");
            }
            let mut request = String::new();
            BufReader::new(stream.try_clone().expect("clone stale health stream"))
                .read_line(&mut request)
                .expect("read stale health request");
            let response = ServiceResponse::Health {
                ok: true,
                service_socket: socket_path.display().to_string(),
                protocol_version: 1,
                service_version: "stale-test".to_string(),
                capabilities: vec![],
                desktop_env: Default::default(),
                browser_env: Default::default(),
            };
            serde_json::to_writer(&mut stream, &response).expect("write stale health response");
            stream.write_all(b"\n").expect("terminate stale response");
        }
    }

    fn wait_for_test_path(path: &std::path::Path, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {}",
                path.display()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn command_env_value<'a>(
        command: &'a Command,
        key: &str,
    ) -> Option<Option<&'a std::ffi::OsStr>> {
        command
            .get_envs()
            .find(|(candidate, _)| *candidate == key)
            .map(|(_, value)| value)
    }

    fn child_id(client: &ServiceClient) -> Result<u32> {
        let child_guard = client
            .child
            .lock()
            .map_err(|_| anyhow!("child state mutex was poisoned"))?;
        child_guard
            .as_ref()
            .map(Child::id)
            .ok_or_else(|| anyhow!("expected spawned service child"))
    }

    fn terminate_child(client: &ServiceClient) -> Result<()> {
        let mut child_guard = client
            .child
            .lock()
            .map_err(|_| anyhow!("child state mutex was poisoned"))?;
        if let Some(child) = child_guard.as_mut() {
            child.kill()?;
            let _ = child.wait()?;
        }
        Ok(())
    }

    /// The fake daemon exits once this test process is gone, so a failed test
    /// never leaves it serving a deleted temp directory forever.
    fn write_fake_service(
        path: &std::path::Path,
        env: &Env,
        spawn_count_path: Option<&std::path::Path>,
    ) {
        let json = |value: serde_json::Value| value.to_string();
        let script = FAKE_SERVICE
            .replace("__OWNER_PID__", &std::process::id().to_string())
            .replace(
                "__SPAWN_COUNT_PATH__",
                &json(spawn_count_path.unwrap_or("".as_ref()).to_str().into()),
            )
            .replace(
                "__BROWSER_PATHS__",
                &json(serde_json::json!(browser_health_paths(env))),
            );
        sky_cua_platform::test_support::write_executable(path, &script);
    }

    const FAKE_SERVICE: &str = r#"#!/usr/bin/env python3
import json
import fcntl
import os
import socket
import sys
import threading
import time

def exit_with_owner():
    while True:
        try:
            os.kill(__OWNER_PID__, 0)
        except ProcessLookupError:
            os._exit(0)
        time.sleep(0.2)
threading.Thread(target=exit_with_owner, daemon=True).start()

if len(sys.argv) < 2 or sys.argv[1] != "daemon":
    raise SystemExit("expected daemon mode")

path = os.environ["SKY_CUA_SERVICE_SOCKET_PATH"]
lock = open(path + ".lock", "a+")
try:
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
except BlockingIOError:
    raise SystemExit(0)
lock.seek(0)
lock.truncate()
lock.write(str(os.getpid()) + "\n")
lock.flush()
spawn_count_path = __SPAWN_COUNT_PATH__
if spawn_count_path:
    with open(spawn_count_path, "a") as count:
        count.write("spawn\n")
try:
    os.unlink(path)
except FileNotFoundError:
    pass

server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
server.bind(path)
server.listen(8)

while True:
    conn, _ = server.accept()
    with conn:
        data = b""
        while not data.endswith(b"\n"):
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        request = json.loads(data.decode("utf-8"))
        if request.get("type") == "health":
            response = {
                "type": "health",
                "ok": True,
                "service_socket": path,
                "capabilities": ["browser_control.v1", "browser_control.mode=browse"],
                "desktop_env": {
                    key: os.environ[key] for key in [
                        "DBUS_SESSION_BUS_ADDRESS",
                        "DESKTOP_SESSION",
                        "DISPLAY",
                        "PATH",
                        "WAYLAND_DISPLAY",
                        "XDG_CURRENT_DESKTOP",
                        "XDG_RUNTIME_DIR",
                        "XDG_SESSION_TYPE",
                    ]
                    if os.environ.get(key)
                },
                "browser_env": __BROWSER_PATHS__,
            }
        else:
            response = {"type": "error", "code": "UnexpectedRequest", "message": request.get("type", "<missing>")}
        conn.sendall(json.dumps(response).encode("utf-8") + b"\n")
"#;
}
