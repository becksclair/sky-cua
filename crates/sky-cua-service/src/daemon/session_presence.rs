use std::time::Instant;

use sky_cua_platform::model::SessionPresenceStatus;

use super::phone::phone_request_is_write;
use super::*;

impl ServiceDaemon {
    /// Marks presence-relevant activity for the lifetime of `request`. The
    /// returned guard keeps the idle watchdog off while the request runs and
    /// restarts the idle window when it ends, including when it is dropped.
    pub(super) fn track_session_presence_activity(
        &self,
        request: &ServiceRequest,
    ) -> Option<PresenceActivityGuard<'_>> {
        let explicit_ensure = matches!(
            request,
            ServiceRequest::SessionPresence {
                action: SessionPresenceAction::Ensure(_)
            }
        );
        (self.session_presence_config.enabled
            && (explicit_ensure || request_should_hold_presence(request)))
        .then(|| self.session_presence_activity.begin())
    }

    pub(super) async fn ensure_session_presence_for_request(&self, request: &ServiceRequest) {
        if !self.session_presence_config.enabled || !request_should_hold_presence(request) {
            return;
        }

        let mut hold = self.session_presence_held.lock().await;
        if hold.owned && hold.satisfied {
            return;
        }

        let mut intent = self.session_presence_config.intent();
        // A retry after partial acquisition must not unlock again: the user
        // may have locked the session since the first attempt.
        intent.unlock &= !hold.owned;
        match self.backend.ensure_session_presence(intent).await {
            Ok(status) => {
                debug!(
                    backend = status.backend,
                    supported = status.supported,
                    lock_inhibited = status.lock_inhibited,
                    suspend_inhibited = status.suspend_inhibited,
                    detail = status.detail,
                    "session presence ensured"
                );
                hold.owned = true;
                hold.satisfied = status_covers_intent(&status, intent);
            }
            Err(error) => {
                debug!(
                    code = error.code,
                    message = error.message,
                    "session presence ensure failed"
                );
            }
        }
    }

    /// Wakes the display before a request that looks at it or acts on it by
    /// sight, and refuses the request when the display stays asleep. Otherwise
    /// the answer would be a black picture that looks like a valid one, so this
    /// does not depend on the presence hold.
    pub(super) async fn wake_displays_for_request(
        &self,
        request: &ServiceRequest,
        peer: Option<&CuaCancellation>,
    ) -> Result<(), Box<ServiceResponse>> {
        if !needs_display(request) {
            return Ok(());
        }
        let context = request_context(request);
        if context.is_some_and(|context| context.validate().is_err()) {
            // The handler refuses it.
            return Ok(());
        }
        let limit = context.map_or(self.desktop_request_deadline, |context| {
            Duration::from_millis(context.deadline_ms().into())
        });
        let peer = peer.cloned().unwrap_or_default();

        let woke = tokio::select! {
            biased;
            // The handler reports the cancellation in its own way.
            () = peer.cancelled() => return Ok(()),
            woke = self.backend.wake_displays() => woke,
            () = tokio::time::sleep(limit) => {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_DEADLINE_EXCEEDED",
                    "the deadline elapsed while the display was waking up",
                    context,
                    Some("never"),
                )));
            }
        };
        match woke {
            Ok(woke) => {
                if woke {
                    debug!("woke a sleeping display");
                }
                Ok(())
            }
            Err(error) => {
                warn!(
                    code = error.code,
                    message = error.message,
                    "display wake failed"
                );
                Err(Box::new(cua_error_response(
                    error.code,
                    error.message,
                    context,
                    None,
                )))
            }
        }
    }

    /// An explicit ensure defines the hold until it is released, so automatic
    /// acquisition does not widen or retry it.
    pub(super) async fn ensure_explicit_session_presence(
        &self,
        intent: SessionPresenceIntent,
    ) -> ServiceResponse {
        if !self.session_presence_config.enabled {
            return session_presence_disabled_response();
        }
        let mut hold = self.session_presence_held.lock().await;
        match self.backend.ensure_session_presence(intent).await {
            Ok(status) => {
                *hold = PresenceHold {
                    owned: true,
                    satisfied: true,
                };
                ServiceResponse::SessionPresence { status }
            }
            Err(error) => error_response(error.code, error.message),
        }
    }

    pub(super) async fn release_explicit_session_presence(&self, relock: bool) -> ServiceResponse {
        if !self.session_presence_config.enabled {
            return session_presence_disabled_response();
        }
        let mut hold = self.session_presence_held.lock().await;
        match self.backend.release_session_presence(relock).await {
            Ok(status) => {
                *hold = PresenceHold::after_release(&status);
                ServiceResponse::SessionPresence { status }
            }
            Err(error) => error_response(error.code, error.message),
        }
    }

    pub(super) async fn release_idle_session_presence_if_needed(&self) {
        if !self.session_presence_config.enabled {
            return;
        }

        // Check idleness under the hold lock so a request that starts while
        // the watchdog waits is either seen as in flight or re-acquires after.
        let mut hold = self.session_presence_held.lock().await;
        if !hold.owned {
            return;
        }
        let idle_long_enough = self
            .session_presence_activity
            .idle_for()
            .is_some_and(|idle| idle >= self.session_presence_config.idle_release);
        if !idle_long_enough {
            return;
        }

        *hold = match self
            .backend
            .release_session_presence(self.session_presence_config.relock)
            .await
        {
            Ok(status) => {
                debug!(
                    backend = status.backend,
                    supported = status.supported,
                    lock_inhibited = status.lock_inhibited,
                    suspend_inhibited = status.suspend_inhibited,
                    detail = status.detail,
                    "session presence released after idle timeout"
                );
                PresenceHold::after_release(&status)
            }
            Err(error) => {
                debug!(
                    code = error.code,
                    message = error.message,
                    "session presence idle release failed"
                );
                PresenceHold::default()
            }
        };
    }
}

/// What the daemon owns of the backend's session presence.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct PresenceHold {
    /// An ensure succeeded since the last release, so the watchdog must
    /// release (and relock, when configured) after idle.
    pub(super) owned: bool,
    /// Every requested resource is held, or the hold was explicit.
    pub(super) satisfied: bool,
}

impl PresenceHold {
    /// A resource the backend still reports held after release stays owned,
    /// so the watchdog retries the release instead of leaking it.
    fn after_release(status: &SessionPresenceStatus) -> Self {
        Self {
            owned: status.lock_inhibited || status.suspend_inhibited,
            satisfied: false,
        }
    }
}

fn status_covers_intent(status: &SessionPresenceStatus, intent: SessionPresenceIntent) -> bool {
    !status.supported
        || ((!intent.inhibit_lock || status.lock_inhibited)
            && (!intent.inhibit_suspend || status.suspend_inhibited))
}

/// Presence-relevant requests in flight and when the last one ended. Read-only
/// probes are not tracked, so they cannot keep a hold alive.
#[derive(Debug)]
pub(super) struct PresenceActivity {
    state: std::sync::Mutex<PresenceActivityState>,
}

#[derive(Debug)]
struct PresenceActivityState {
    in_flight: usize,
    last_ended: Instant,
}

impl Default for PresenceActivity {
    fn default() -> Self {
        Self {
            state: std::sync::Mutex::new(PresenceActivityState {
                in_flight: 0,
                last_ended: Instant::now(),
            }),
        }
    }
}

impl PresenceActivity {
    fn begin(&self) -> PresenceActivityGuard<'_> {
        self.lock().in_flight += 1;
        PresenceActivityGuard { activity: self }
    }

    /// `None` while a tracked request is in flight.
    fn idle_for(&self) -> Option<Duration> {
        let state = self.lock();
        (state.in_flight == 0).then(|| state.last_ended.elapsed())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PresenceActivityState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(super) struct PresenceActivityGuard<'a> {
    activity: &'a PresenceActivity,
}

impl Drop for PresenceActivityGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.activity.lock();
        state.in_flight -= 1;
        state.last_ended = Instant::now();
    }
}

impl SessionPresenceConfig {
    const DEFAULT_IDLE_RELEASE_SECS: u64 = 90;

    pub(super) fn from_env() -> Self {
        Self {
            enabled: env_bool("SKY_CUA_PRESENCE_ENABLED", false),
            idle_release: Duration::from_secs(env_u64(
                "SKY_CUA_PRESENCE_IDLE_RELEASE_SECS",
                Self::DEFAULT_IDLE_RELEASE_SECS,
            )),
            unlock: env_bool("SKY_CUA_PRESENCE_UNLOCK", true),
            relock: env_bool("SKY_CUA_PRESENCE_RELOCK", true),
            inhibit_lock: env_bool("SKY_CUA_PRESENCE_INHIBIT_LOCK", true),
            inhibit_suspend: env_bool("SKY_CUA_PRESENCE_INHIBIT_SUSPEND", true),
        }
    }

    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        Self {
            enabled: false,
            idle_release: Duration::from_secs(Self::DEFAULT_IDLE_RELEASE_SECS),
            unlock: true,
            relock: true,
            inhibit_lock: true,
            inhibit_suspend: true,
        }
    }

    fn intent(&self) -> SessionPresenceIntent {
        SessionPresenceIntent {
            unlock: self.unlock,
            inhibit_lock: self.inhibit_lock,
            inhibit_suspend: self.inhibit_suspend,
        }
    }
}

pub(super) fn session_presence_disabled_response() -> ServiceResponse {
    error_response(
        sky_cua_platform::BackendErrorCode::ActionUnsupportedForEnvironment.as_str(),
        "session presence is disabled; set SKY_CUA_PRESENCE_ENABLED=1 on the daemon to allow \
         unlock and inhibitor requests",
    )
}

fn env_bool(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

pub(super) fn request_should_hold_presence(request: &ServiceRequest) -> bool {
    match request {
        // This runs before dispatch can refuse a strict action. It must not
        // wake a display, acquire an inhibitor or extend an existing hold.
        ServiceRequest::MacSequence { plan, .. } => !plan.background_only,
        ServiceRequest::LinuxSequence { plan, .. } => !plan.background_only,
        ServiceRequest::MacOperatorSession { action, .. } => matches!(
            action.as_ref(),
            sky_cua_platform::model::OperatorSessionAction::Open {
                mode: sky_cua_platform::model::OperatorSessionMode::Full,
                ..
            } | sky_cua_platform::model::OperatorSessionAction::Propose { .. }
                | sky_cua_platform::model::OperatorSessionAction::Resume { .. }
        ),
        ServiceRequest::ActivateWindow {
            background_only, ..
        }
        | ServiceRequest::McpAction {
            background_only, ..
        }
        | ServiceRequest::MacAppShot {
            background_only, ..
        }
        | ServiceRequest::MacAction {
            background_only, ..
        } => !background_only,
        ServiceRequest::Health
        | ServiceRequest::Doctor
        | ServiceRequest::AgentCursorStatus
        | ServiceRequest::MacCompactMap { .. }
        | ServiceRequest::MacMenu { .. }
        // Guide-only marks never wake a display or take an inhibitor.
        | ServiceRequest::MacGuidance { .. }
        | ServiceRequest::PhoneDirectCreateEnrollment
        | ServiceRequest::SessionPresence { .. }
        | ServiceRequest::CancelTurn { .. }
        | ServiceRequest::CancelBrowserOperation { .. }
        | ServiceRequest::BrowserClientDisconnected { .. } => false,
        ServiceRequest::Browser { request, .. } => !matches!(
            request,
            BrowserRequest::Status | BrowserRequest::ListTabs { .. }
        ),
        // Phone control drives an Android device, but a write action (tap/swipe/
        // type/press, an app/notification mutation, connect/pair/install) is an
        // active operation the agent is mid-flow on, so it holds presence the same
        // way a desktop write does. Read-only phone perception (status, listing,
        // observe, screenshot, capability/companion queries) does not.
        ServiceRequest::Phone { request, .. } => phone_request_is_write(request),
        _ => true,
    }
}

/// Whether a request looks at the desktop or sends input to it. Background work
/// does neither, nor does a launch or a sequence, which presses named controls.
fn needs_display(request: &ServiceRequest) -> bool {
    match request {
        ServiceRequest::AppShotCapture { .. }
        | ServiceRequest::Click { .. }
        | ServiceRequest::Drag { .. }
        | ServiceRequest::ExecuteAction { .. }
        | ServiceRequest::GetScreenshot { .. }
        | ServiceRequest::LinuxAction { .. }
        | ServiceRequest::Move { .. }
        | ServiceRequest::PressKey { .. }
        | ServiceRequest::Screenshot { .. }
        | ServiceRequest::Scroll { .. }
        | ServiceRequest::TypeText { .. } => true,
        ServiceRequest::GetAppState { capture_screen, .. }
        | ServiceRequest::GetAppStateForWindow { capture_screen, .. } => {
            *capture_screen != CaptureScreenMode::Never
        }
        ServiceRequest::ActivateWindow {
            background_only, ..
        }
        | ServiceRequest::McpAction {
            background_only, ..
        } => !background_only,
        _ => false,
    }
}

/// The context of a request that [`needs_display`], if it has one.
fn request_context(request: &ServiceRequest) -> Option<&CuaRequestContext> {
    match request {
        ServiceRequest::Click { context, .. }
        | ServiceRequest::Drag { context, .. }
        | ServiceRequest::Move { context, .. }
        | ServiceRequest::PressKey { context, .. }
        | ServiceRequest::Scroll { context, .. }
        | ServiceRequest::TypeText { context, .. } => Some(context),
        ServiceRequest::ActivateWindow { context, .. }
        | ServiceRequest::GetScreenshot { context, .. }
        | ServiceRequest::LinuxAction { context, .. } => context.as_ref(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cua_screenshot_acquires_automatic_session_presence() {
        assert!(request_should_hold_presence(
            &ServiceRequest::GetScreenshot {
                context: None,
                mouse_size_px: None,
            }
        ));
    }
}
