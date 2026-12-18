//! Guide-only overlay-host commands for the public `mac_guidance` request.
//!
//! These never touch cursor state, input, focus, or the desktop lane. Each
//! command is one bounded host round trip on a blocking thread, so a stalled
//! host can only delay the guidance caller, never a desktop action.
use std::time::{Duration, Instant};

use sky_cua_platform::model::{
    CuaCancellation, GuidanceCommand, GuidanceStatus, MacGuidanceCaptureProtection,
};

use super::*;

/// Outcome of one guidance round trip.
#[derive(Debug, Clone)]
pub(crate) struct GuidanceHostReply {
    pub delivered: bool,
    pub ok: bool,
    pub transitioned_to_empty: bool,
    pub status: Option<GuidanceStatus>,
    pub capabilities: AgentCursorCapabilities,
    pub protection: MacGuidanceCaptureProtection,
    pub diagnostics: Vec<DiagnosticEntry>,
    pub round_trip_us: u64,
}

/// Reason a guidance overlay wait ended before the host replied.
#[derive(Debug, Clone)]
pub(crate) enum GuidanceHostWaitError {
    Cancelled,
    Timeout(String),
    Failed(String),
}

impl OverlayController {
    pub(crate) fn send_guidance(&mut self, command: GuidanceCommand) -> GuidanceHostReply {
        let started = Instant::now();
        let was_active = self.host_guidance_active;
        let mut reply = GuidanceHostReply {
            delivered: false,
            ok: false,
            transitioned_to_empty: false,
            status: None,
            capabilities: AgentCursorCapabilities::default(),
            protection: MacGuidanceCaptureProtection::None,
            diagnostics: Vec::new(),
            round_trip_us: 0,
        };
        if self.agent_cursor_mode == CursorMode::Never {
            reply.diagnostics.push(diagnostic(
                "GuidanceOverlayDisabled",
                "Guidance needs the overlay host, which is disabled on this service.",
                Some(format!("{AGENT_CURSOR_ENV}=never")),
            ));
        } else {
            match self
                .host
                .send(OverlayHostMessage::guidance_command(command))
            {
                Ok(host_reply) => {
                    reply.delivered = host_reply.version == OVERLAY_HOST_PROTOCOL_VERSION;
                    reply.ok = reply.delivered && host_reply.ok;
                    reply.status = host_reply.guidance_status.clone();
                    reply.transitioned_to_empty = was_active
                        && reply.ok
                        && reply
                            .status
                            .as_ref()
                            .is_some_and(|status| status.active_mark_count == 0);
                    reply.diagnostics = self.apply_host_reply(host_reply);
                }
                Err(diagnostic) => {
                    if matches!(
                        diagnostic.code.as_str(),
                        "AgentCursorHostUnavailable" | "AgentCursorHostRequestFailed"
                    ) {
                        self.host_capabilities = None;
                        self.host_guidance_active = false;
                        self.host_lifecycle_state =
                            AgentOverlayHostLifecycleState::ProcessUnavailable;
                    }
                    reply.diagnostics.push(diagnostic);
                }
            }
        }
        reply.capabilities = self.capabilities();
        reply.protection = self.guidance_capture_protection();
        reply.round_trip_us = elapsed_us(started);
        reply
    }

    /// How this service keeps guidance out of model-visible captures (#132).
    pub(crate) fn guidance_capture_protection(&self) -> MacGuidanceCaptureProtection {
        let Some(capabilities) = self.host_capabilities.as_ref() else {
            return MacGuidanceCaptureProtection::None;
        };
        if self.agent_cursor_mode == CursorMode::Never || !capabilities.visible_overlay {
            return MacGuidanceCaptureProtection::None;
        }
        let proven = capabilities.capture_exclusion
            && capabilities
                .guidance
                .as_ref()
                .is_some_and(|guidance| guidance.capture_exclusion_proven);
        if proven {
            MacGuidanceCaptureProtection::WindowServerExclusion
        } else if self.hide_for_capture_mode != CursorMode::Never {
            MacGuidanceCaptureProtection::ServiceCaptureBarrier
        } else {
            MacGuidanceCaptureProtection::None
        }
    }
}

impl ActionVisuals {
    /// Capture protection from the last host reply, without a round trip.
    /// Returns `Ok(None)` when the lock was acquired cleanly but no host reply
    /// has been cached yet; returns `Err` when the lock wait timed out or was
    /// cancelled so callers do not fall through to a second stalled probe.
    pub(crate) async fn cached_guidance_protection(
        &self,
        timeout: Duration,
        cancel: Option<&CuaCancellation>,
    ) -> Result<Option<MacGuidanceCaptureProtection>, GuidanceHostWaitError> {
        if cancel.is_some_and(CuaCancellation::is_cancelled) {
            return Err(GuidanceHostWaitError::Cancelled);
        }
        if timeout.is_zero() {
            return Err(GuidanceHostWaitError::Timeout(
                "The overlay host did not answer the guidance command in time: timeout_ms=0"
                    .to_string(),
            ));
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let lock_fut = self.controller.lock();
        let guard = match cancel {
            Some(cancel) => tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(GuidanceHostWaitError::Cancelled),
                res = tokio::time::timeout_at(deadline, lock_fut) => match res {
                    Ok(guard) => guard,
                    Err(_) => return Err(GuidanceHostWaitError::Timeout(format!(
                        "The overlay host did not answer the guidance command in time: timeout_ms={}",
                        timeout.as_millis()
                    ))),
                },
            },
            None => match tokio::time::timeout_at(deadline, lock_fut).await {
                Ok(guard) => guard,
                Err(_) => {
                    return Err(GuidanceHostWaitError::Timeout(format!(
                        "The overlay host did not answer the guidance command in time: timeout_ms={}",
                        timeout.as_millis()
                    )));
                }
            },
        };
        Ok(guard
            .host_capabilities
            .is_some()
            .then(|| guard.guidance_capture_protection()))
    }

    /// Runs one guidance command on a blocking thread. `timeout` and `cancel`
    /// bound the caller's wait: an elapsed wait or cancellation leaves any
    /// in-flight round trip to finish in the background without blocking.
    pub(crate) async fn guidance(
        &self,
        command: GuidanceCommand,
        timeout: Duration,
        cancel: Option<&CuaCancellation>,
    ) -> Result<GuidanceHostReply, GuidanceHostWaitError> {
        if cancel.is_some_and(CuaCancellation::is_cancelled) {
            return Err(GuidanceHostWaitError::Cancelled);
        }
        if timeout.is_zero() {
            return Err(GuidanceHostWaitError::Timeout(
                "The overlay host did not answer the guidance command in time: timeout_ms=0"
                    .to_string(),
            ));
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let controller = self.controller.clone();
        let work = async move {
            let mut guard = controller.lock_owned().await;
            tokio::task::spawn_blocking(move || guard.send_guidance(command)).await
        };
        let result = match cancel {
            Some(cancel) => tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(GuidanceHostWaitError::Cancelled),
                res = tokio::time::timeout_at(deadline, work) => res,
            },
            None => tokio::time::timeout_at(deadline, work).await,
        };
        match result {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(error)) => Err(GuidanceHostWaitError::Failed(format!(
                "The guidance overlay round trip failed: {error}"
            ))),
            Err(_) => Err(GuidanceHostWaitError::Timeout(format!(
                "The overlay host did not answer the guidance command in time: timeout_ms={}",
                timeout.as_millis()
            ))),
        }
    }
}

fn elapsed_us(started: Instant) -> u64 {
    started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
}
