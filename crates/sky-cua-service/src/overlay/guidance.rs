//! Guide-only overlay-host commands for the public `mac_guidance` request.
//!
//! These never touch cursor state, input, focus, or the desktop lane. Each
//! command is one bounded host round trip on a blocking thread, so a stalled
//! host can only delay the guidance caller, never a desktop action.
use std::time::{Duration, Instant};

use sky_cua_platform::model::{GuidanceCommand, GuidanceStatus, MacGuidanceCaptureProtection};

use super::*;

/// Outcome of one guidance round trip.
#[derive(Debug, Clone)]
pub(crate) struct GuidanceHostReply {
    pub delivered: bool,
    pub ok: bool,
    pub status: Option<GuidanceStatus>,
    pub capabilities: AgentCursorCapabilities,
    pub protection: MacGuidanceCaptureProtection,
    pub diagnostics: Vec<DiagnosticEntry>,
    pub round_trip_us: u64,
}

impl OverlayController {
    pub(crate) fn send_guidance(&mut self, command: GuidanceCommand) -> GuidanceHostReply {
        let started = Instant::now();
        let mut reply = GuidanceHostReply {
            delivered: false,
            ok: false,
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
                    reply.diagnostics = self.apply_host_reply(host_reply);
                }
                Err(diagnostic) => {
                    if diagnostic.code == "AgentCursorHostUnavailable" {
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
    /// `None` until the host has answered once since it last (re)started.
    pub(crate) async fn cached_guidance_protection(
        &self,
        timeout: Duration,
    ) -> Option<MacGuidanceCaptureProtection> {
        let controller = tokio::time::timeout(timeout, self.controller.lock())
            .await
            .ok()?;
        controller
            .host_capabilities
            .is_some()
            .then(|| controller.guidance_capture_protection())
    }

    /// Runs one guidance command on a blocking thread. `timeout` bounds the
    /// caller's wait: an elapsed wait leaves the round trip to finish in the
    /// background and reports `GuidanceHostTimeout`.
    pub(crate) async fn guidance(
        &self,
        command: GuidanceCommand,
        timeout: Duration,
    ) -> Result<GuidanceHostReply, DiagnosticEntry> {
        let deadline = tokio::time::Instant::now() + timeout;
        let controller = self.controller.clone();
        let work = async move {
            let mut guard = controller.lock_owned().await;
            tokio::task::spawn_blocking(move || guard.send_guidance(command)).await
        };
        match tokio::time::timeout_at(deadline, work).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(error)) => Err(diagnostic(
                "GuidanceHostFailed",
                "The guidance overlay round trip failed.",
                Some(error.to_string()),
            )),
            Err(_) => Err(diagnostic(
                "GuidanceHostTimeout",
                "The overlay host did not answer the guidance command in time.",
                Some(format!("timeout_ms={}", timeout.as_millis())),
            )),
        }
    }
}

fn elapsed_us(started: Instant) -> u64 {
    started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
}
