use async_trait::async_trait;

use crate::Env;
use crate::diagnostics::{BackendError, BackendErrorCode};
use crate::local_control::{Interruption, LocalControl, OnInterrupt};
use crate::model::{
    AccessibilitySetupReport, ActionOutcome, ActionRequest, AppInfo, AppSelector, AppStateSnapshot,
    CaptureBackendKind, CaptureScreenMode, CuaBackendRequest, CuaBackendResponse, CuaCancellation,
    DiagnosticEntry, DisplayInfo, DisplayTarget, DoctorCheck, DoctorReadiness, DoctorReport,
    EnvironmentInfo, HeuristicMatch, InputBackendKind, LaunchedApplication, ObservationClose,
    ObservationEvidence, ObservationMark, PortalTokenResetOutcome, SemanticBackendKind,
    SessionPresenceIntent, SessionPresenceStatus, WindowInfo, WindowTarget,
    WindowTargetingSetupReport,
};

/// Which window a backend's `execute_action` acts on, and so what the
/// service must verify about an action's AppShot window before dispatch.
/// CUA actions carry no window and always go to the focused one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionTargeting {
    /// Input goes to whichever window has focus. The service must see the
    /// AppShot's window focused before it dispatches.
    FocusedWindow,
    /// The backend delivers each action to the window of the request's own
    /// snapshot (`resolved_focused_app.window_handle`), brings that window
    /// forward itself when an input needs it, and fails the action
    /// otherwise. The service only needs the window to still exist.
    RequestWindow,
}

#[async_trait]
pub trait DesktopBackend: Send + Sync {
    async fn prepare_automation_permissions(&self) -> Result<(), BackendError> {
        Ok(())
    }

    /// How this backend targets actions; see [`ActionTargeting`].
    fn action_targeting(&self) -> ActionTargeting {
        ActionTargeting::FocusedWindow
    }

    /// Whether a drag would end inside the window it starts in, at the point
    /// that this backend would use. Any doubt is `false`. Another window can
    /// still come to the front during the drag.
    fn drag_stays_in_window(&self, _request: &ActionRequest) -> bool {
        false
    }

    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError>;
    async fn doctor(&self) -> Result<DoctorReport, BackendError> {
        let environment = self.probe_environment().await?;
        let mut checks = Vec::new();
        checks.push(DoctorCheck {
            name: "semantic_backend".to_string(),
            ok: environment.semantic_backend != SemanticBackendKind::None,
            detail: format!("{:?}", environment.semantic_backend),
        });
        checks.push(DoctorCheck {
            name: "capture_backend".to_string(),
            ok: environment.capture_backend != CaptureBackendKind::None,
            detail: format!("{:?}", environment.capture_backend),
        });
        checks.push(DoctorCheck {
            name: "input_backend".to_string(),
            ok: environment.input_backend != InputBackendKind::None,
            detail: format!("{:?}", environment.input_backend),
        });
        let can_build_accessibility_tree =
            environment.semantic_backend != SemanticBackendKind::None;
        let can_capture_screen = environment.capture_backend != CaptureBackendKind::None;
        let can_send_input = environment.input_backend != InputBackendKind::None;
        let mut blockers = Vec::new();
        if !can_build_accessibility_tree {
            blockers.push("AT-SPI semantic accessibility is unavailable".to_string());
        }
        if !can_capture_screen {
            blockers.push("No screenshot/capture backend is available".to_string());
        }
        if !can_send_input {
            blockers.push("No physical input backend is available".to_string());
        }
        let recommended_next_step = if blockers.is_empty() {
            "Computer Use core backends are ready.".to_string()
        } else {
            format!("{}.", blockers.join(". "))
        };

        Ok(DoctorReport {
            environment,
            checks,
            readiness: DoctorReadiness {
                can_register_mcp_tools: true,
                can_build_accessibility_tree,
                can_capture_screen,
                can_send_input,
                can_list_windows: false,
                can_target_windows: false,
                can_inhibit_presence: false,
                can_unlock_session: false,
                recommended_next_step,
                blockers,
            },
            platform: None,
            display_topology: None,
            session_env: None,
            portal: None,
            accessibility: None,
            windowing: None,
            input: None,
            browser_integration: None,
            session_presence: None,
        })
    }
    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError>;
    fn session_env_diagnostics(&self) -> Vec<DiagnosticEntry> {
        Vec::new()
    }
    async fn setup_accessibility(&self) -> Result<AccessibilitySetupReport, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "accessibility setup is only available on Linux backends",
        ))
    }
    async fn setup_window_targeting(&self) -> Result<WindowTargetingSetupReport, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "window targeting setup is only available on Linux backends",
        ))
    }
    /// Launch an application into the backend's own desktop session.
    ///
    /// The child inherits the daemon's environment unchanged; in the isolated
    /// desktop that inherited environment (`DISPLAY=:N`, sandbox session bus, no
    /// `WAYLAND_DISPLAY`) is what keeps the launched window inside the private
    /// desktop. Backends that cannot launch applications return an unsupported
    /// error.
    async fn launch_application(
        &self,
        _command: &str,
        _args: &[String],
    ) -> Result<LaunchedApplication, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "application launch is only available on Linux backends",
        ))
    }
    /// Refuse an installed application before anything is launched: macOS needs
    /// the machine-level opt-in and a bundle identifier.
    fn check_installed_application(&self, id: &str, env: &Env) -> Result<(), BackendError> {
        crate::config::resolved_macos_app_launch_with_env(env).map_err(|message| BackendError {
            code: "MacosAppLaunchDisabled",
            message,
        })?;
        crate::model::validate_bundle_identifier(id)
            .map_err(|message| BackendError::new(BackendErrorCode::InvalidRequest, message))
    }
    /// Launch, or reuse the running instance of, the one installed application
    /// registered for `bundle_id`, and return its own process id. On Linux the
    /// identifier is the name of its desktop entry. Never accepts a command
    /// line. Backends without a native application registry return an
    /// unsupported error.
    async fn launch_installed_application(
        &self,
        _bundle_id: &str,
    ) -> Result<LaunchedApplication, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "launching an installed application is only available on macOS and Linux",
        ))
    }
    async fn list_windows(&self) -> Result<Vec<WindowInfo>, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "window listing is not available for this backend",
        ))
    }
    async fn focused_window(&self) -> Result<Option<WindowInfo>, BackendError> {
        Ok(self
            .list_windows()
            .await?
            .into_iter()
            .find(|window| window.focused))
    }
    async fn resolve_window_target(
        &self,
        _target: &WindowTarget,
    ) -> Result<WindowInfo, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "window target resolution is not available for this backend",
        ))
    }
    /// Enumerate the host display topology (logical rects, pixel sizes, scale).
    ///
    /// Defaults to an empty list for backends without display discovery; callers
    /// that derive geometry from the host displays (e.g. phone-scale scrcpy mirror
    /// sizing) must treat an empty result as "topology unknown" and fall back,
    /// never as "no displays exist".
    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, BackendError> {
        Ok(Vec::new())
    }
    async fn activate_window(&self, _target: WindowTarget) -> Result<ActionOutcome, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "window activation is not available for this backend",
        ))
    }
    async fn get_app_state(
        &self,
        selector: Option<AppSelector>,
        capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError>;
    /// Read accessibility state for one already-resolved compositor window.
    ///
    /// Backends must fail closed rather than substituting a different app or
    /// window when the native window cannot be correlated exactly.
    async fn get_app_state_for_window(
        &self,
        _window: &WindowInfo,
        _capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "exact-window accessibility is not available for this backend",
        ))
    }
    async fn screenshot(
        &self,
        target: Option<WindowTarget>,
        display_target: Option<DisplayTarget>,
    ) -> Result<AppStateSnapshot, BackendError> {
        if target.is_some() || display_target.is_some() {
            return Err(BackendError::new(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "targeted screenshots are not available for this backend",
            ));
        }
        self.get_app_state(None, CaptureScreenMode::Always).await
    }
    /// Samples what a read of `window` is about to depend on. `None` means the
    /// backend cannot check its observations.
    async fn open_observation(
        &self,
        _window: &WindowInfo,
    ) -> Result<Option<ObservationMark>, BackendError> {
        Ok(None)
    }
    /// Samples the same state after the read that produced `snapshot`.
    async fn close_observation(
        &self,
        _snapshot: &AppStateSnapshot,
        opened: &ObservationMark,
    ) -> ObservationClose {
        ObservationClose {
            now: Some(opened.clone()),
            attachments: ObservationEvidence::Missing,
            pixels: ObservationEvidence::Missing,
            semantics: ObservationEvidence::Missing,
            effect_pending: false,
        }
    }
    /// The current state of an earlier mark's window. `None` when it is gone.
    async fn sample_observation(&self, _mark: &ObservationMark) -> Option<ObservationMark> {
        None
    }
    /// Releases references retained for a snapshot that will not be published,
    /// so repeated failures cannot evict those of the last valid one.
    fn discard_observation(&self, _snapshot_id: &str) {}
    async fn execute_action(&self, request: ActionRequest) -> Result<ActionOutcome, BackendError>;
    /// Keep ownership of any native input until it has been released.
    async fn execute_mcp_action(
        &self,
        _request: ActionRequest,
        _cancellation: CuaCancellation,
    ) -> Result<ActionOutcome, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "cancellable desktop actions are unavailable for this backend",
        ))
    }
    fn supports_mac_cua(&self) -> bool {
        false
    }
    /// Pulls a bounded, read-only compact control map (or incremental delta
    /// when `options.base_revision` matches this session's retained revision)
    /// for one macOS window. Never publishes an AppShot or grants action
    /// authority.
    async fn mac_compact_map(
        &self,
        _session_id: &str,
        _target: Option<&crate::model::MacWindowTarget>,
        _frontmost: bool,
        _options: &crate::model::MacCompactMapOptions,
    ) -> Result<
        (
            crate::model::MacWindowTarget,
            crate::model::CompactContextUpdate,
            usize,
        ),
        BackendError,
    > {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "macOS compact control maps are unavailable on this backend",
        ))
    }
    /// Lists the menu commands of the application behind an observed window.
    /// Opens no menu, moves no focus and sends no input.
    async fn mac_menu(
        &self,
        _snapshot: &AppStateSnapshot,
        _window: &crate::model::MacWindowTarget,
    ) -> Result<crate::model::MacMenu, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "menu commands are unavailable on this backend",
        ))
    }
    async fn execute_sequence_step(
        &self,
        _dispatch: crate::model::MacSequenceDispatch<'_>,
        _cancellation: CuaCancellation,
    ) -> Result<crate::model::MacEffectReceipt, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "verified presses are unavailable for this backend",
        ))
    }
    /// Wait for any in-flight native sequence press calls for `pid` to return
    /// before releasing the desktop lane after an early stop between steps.
    async fn drain_sequence(&self, _pid: u32) -> Result<(), BackendError> {
        Ok(())
    }
    async fn execute_cua_action(
        &self,
        _request: CuaBackendRequest,
        _cancellation: CuaCancellation,
    ) -> Result<CuaBackendResponse, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "the CUA action surface is not available for this backend",
        ))
    }
    /// Starts to watch for the person at the Mac. Call only after that person
    /// has shared a window for control. `interrupted` hears nothing until the
    /// monitor works. An error says what ended the attempt: after `Activity`
    /// or `Lost` a later request can succeed, and `Escape` is still a stop.
    async fn arm_local_control(
        &self,
        _interrupted: OnInterrupt,
    ) -> Result<Box<dyn LocalControl>, Interruption> {
        Err(Interruption::Lost)
    }
    async fn reset_portal_tokens(&self) -> Result<PortalTokenResetOutcome, BackendError> {
        Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "portal token reset is only available on portal-backed Linux sessions",
        ))
    }
    async fn ensure_session_presence(
        &self,
        _intent: SessionPresenceIntent,
    ) -> Result<SessionPresenceStatus, BackendError> {
        Ok(SessionPresenceStatus::unsupported("none"))
    }
    async fn release_session_presence(
        &self,
        _relock: bool,
    ) -> Result<SessionPresenceStatus, BackendError> {
        Ok(SessionPresenceStatus::unsupported("none"))
    }
    async fn session_presence_status(&self) -> SessionPresenceStatus {
        SessionPresenceStatus::unsupported("none")
    }

    /// Turn on displays that went to sleep, so that a capture shows the screen
    /// and not a black picture. `Ok(true)` means that this woke one, `Ok(false)`
    /// that there was nothing to wake or no way to know. An error means that a
    /// display is asleep and stayed asleep.
    async fn wake_displays(&self) -> Result<bool, BackendError> {
        Ok(false)
    }

    /// Drop cached live desktop-session handles (the AT-SPI connection, the
    /// portal RemoteDesktop/ScreenCast session) after a desktop request was
    /// abandoned server-side for exceeding its deadline. Persisted portal
    /// tokens are NOT touched — this only clears in-memory session handles so
    /// the next request opens a fresh connection instead of reusing one that
    /// may still be wedged on the compositor/portal side. Backends with no
    /// live session cache (e.g. Windows) default to a no-op.
    async fn reset_desktop_session_state(&self) {}
}

#[async_trait]
pub trait SemanticBackend: Send + Sync {
    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError>;
    async fn get_app_state(
        &self,
        selector: Option<AppSelector>,
    ) -> Result<AppStateSnapshot, BackendError>;
}

#[async_trait]
pub trait CaptureBackend: Send + Sync {
    async fn capture_summary(&self) -> Result<Option<crate::model::CaptureInfo>, BackendError>;
}

#[async_trait]
pub trait InputBackend: Send + Sync {
    async fn execute_action(&self, request: ActionRequest) -> Result<ActionOutcome, BackendError>;
}

#[async_trait]
pub trait AppDiscoveryBackend: Send + Sync {
    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError>;
}

#[async_trait]
pub trait FocusTracker: Send + Sync {
    async fn focused_app(&self) -> Result<Option<AppInfo>, BackendError>;
}

#[async_trait]
pub trait HeuristicsResolver: Send + Sync {
    async fn resolve(&self, app: &AppInfo) -> Result<Option<HeuristicMatch>, BackendError>;
}
