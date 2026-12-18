//! Public guide-only overlay annotations (`mac.guidance.v1`, issue #180).
//!
//! A caller opens a guidance session and receives an unguessable token. The
//! service owns each session's overlay-host scope and namespaces its mark IDs,
//! so one caller can never name, overwrite, remove, or clear another's marks.
//! Requests bypass the desktop lane, never touch input, focus, activation, or
//! session presence, and bound every overlay-host wait.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sky_cua_platform::model::{
    CuaCancellation, CuaRequestContext, DiagnosticEntry, GuidanceAnchor, GuidanceAuthority,
    GuidanceClearReason, GuidanceCommand, GuidanceInvalidationEvent, GuidanceMarkGeometry,
    GuidanceMarkInput, GuidanceMarkKindTag, GuidanceMarkSpec, GuidanceScope, GuidanceStatus,
    GuidanceTargetRef, GuidanceTone, MAC_GUIDANCE_DEFAULT_IDLE_TTL_MS, MAC_GUIDANCE_MAX_SESSIONS,
    MacGuidanceAction, MacGuidanceCaptureProtection, MacGuidanceHostState, MacGuidanceMark,
    MacGuidanceOp, MacGuidanceResult, MacGuidanceTiming, ServiceResponse,
};

use super::{ServiceDaemon, cua_error_response};
use crate::overlay::GuidanceHostReply;

/// Upper bound on one overlay-host round trip seen by a guidance caller.
#[cfg(not(test))]
const HOST_ROUND_TRIP_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(test)]
const HOST_ROUND_TRIP_TIMEOUT: Duration = Duration::from_millis(300);
/// Poll interval while waiting for the host to present a change.
const PRESENT_POLL: Duration = Duration::from_millis(8);

#[derive(Debug)]
struct Session {
    caller_token: String,
    generation: u64,
    idle_ttl: Duration,
    last_used: Instant,
}

#[derive(Debug, Default)]
pub(super) struct GuidanceSessions {
    sessions: Mutex<HashMap<String, Session>>,
}

enum Auth {
    Ok { generation: u64 },
    Unknown,
    NotOwner,
}

impl GuidanceSessions {
    /// Drops idle sessions and returns their IDs so their marks can be cleared.
    fn reap(&self, now: Instant) -> Vec<String> {
        let mut sessions = self.sessions.lock().unwrap();
        let expired: Vec<String> = sessions
            .iter()
            .filter(|(_, session)| now.duration_since(session.last_used) >= session.idle_ttl)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            sessions.remove(id);
        }
        expired
    }

    fn open(&self, idle_ttl: Duration, now: Instant) -> Option<(String, String)> {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.len() >= MAC_GUIDANCE_MAX_SESSIONS {
            return None;
        }
        let session_id = uuid::Uuid::new_v4().simple().to_string();
        let caller_token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        sessions.insert(
            session_id.clone(),
            Session {
                caller_token: caller_token.clone(),
                generation: 1,
                idle_ttl,
                last_used: now,
            },
        );
        Some((session_id, caller_token))
    }

    fn authorize(&self, session_id: &str, caller_token: &str, now: Instant) -> Auth {
        let mut sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions.get_mut(session_id) else {
            return Auth::Unknown;
        };
        if !token_matches(&session.caller_token, caller_token) {
            return Auth::NotOwner;
        }
        session.last_used = now;
        Auth::Ok {
            generation: session.generation,
        }
    }

    fn advance(&self, session_id: &str, generation: u64) {
        if let Some(session) = self.sessions.lock().unwrap().get_mut(session_id) {
            session.generation = session.generation.max(generation);
        }
    }

    fn close(&self, session_id: &str) {
        self.sessions.lock().unwrap().remove(session_id);
    }
}

fn token_matches(expected: &str, provided: &str) -> bool {
    let a = expected.as_bytes();
    let b = provided.as_bytes();
    let mut diff = u8::from(a.len() != b.len());
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn store_mark_id(session_id: &str, mark_id: &str) -> String {
    format!("{session_id}/{mark_id}")
}

/// Removes this session's store prefix from host diagnostics.
fn scrub(session_id: &str, mut diagnostics: Vec<DiagnosticEntry>) -> Vec<DiagnosticEntry> {
    let prefix = format!("{session_id}/");
    for entry in &mut diagnostics {
        if let Some(details) = entry.details.as_mut() {
            *details = details.replace(&prefix, "");
        }
    }
    diagnostics
}

fn own_marks(session_id: &str, status: Option<&GuidanceStatus>) -> Vec<MacGuidanceMark> {
    let prefix = format!("{session_id}/");
    status
        .map(|status| {
            status
                .marks
                .iter()
                .filter(|mark| mark.session_id == session_id)
                .map(|mark| MacGuidanceMark {
                    id: mark
                        .id
                        .strip_prefix(&prefix)
                        .unwrap_or(&mark.id)
                        .to_string(),
                    generation: mark.generation,
                    kind: mark.kind,
                    authority: mark.authority,
                    visible: mark.visible,
                    hidden_reason: mark.hidden_reason,
                    decision_id: mark.decision_id.clone(),
                    first_paint_us: mark.first_paint_us,
                    expires_at_ms: mark.expires_at_ms,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn host_state(reply: &GuidanceHostReply) -> MacGuidanceHostState {
    let status = reply.status.clone().unwrap_or_default();
    MacGuidanceHostState {
        available: reply.delivered,
        visible_overlay: reply.capabilities.visible_overlay,
        click_through: reply.capabilities.click_through,
        capture_hidden: status.capture_hidden,
        screen_locked: status.screen_locked,
        permission_lost: status.permission_lost,
        reduced_motion: status.reduced_motion,
        active_mark_count: status.active_mark_count,
    }
}

fn elapsed_us(started: Instant) -> u64 {
    started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
}

/// A resolved mark change, ready for the host.
struct MarkChange {
    mark_id: String,
    target: GuidanceTargetRef,
    screen_id: Option<String>,
    anchor: GuidanceAnchor,
    geometry: GuidanceMarkGeometry,
    tone: Option<GuidanceTone>,
    ttl_ms: Option<u64>,
    reduced_motion: Option<bool>,
    require_capture_exclusion: Option<bool>,
}

impl From<GuidanceMarkInput> for MarkChange {
    fn from(input: GuidanceMarkInput) -> Self {
        Self {
            mark_id: input.id,
            target: input.target,
            screen_id: input.screen_id,
            anchor: input.anchor,
            geometry: input.geometry,
            tone: input.tone,
            ttl_ms: input.ttl_ms,
            reduced_motion: input.reduced_motion,
            require_capture_exclusion: input.require_capture_exclusion,
        }
    }
}

impl MarkChange {
    fn into_spec(
        self,
        session_id: &str,
        generation: u64,
        protection: MacGuidanceCaptureProtection,
    ) -> GuidanceMarkSpec {
        let pending = self.geometry.kind_tag() == GuidanceMarkKindTag::PendingDecision;
        GuidanceMarkSpec {
            id: store_mark_id(session_id, &self.mark_id),
            scope: GuidanceScope {
                session_id: session_id.to_string(),
                generation,
                target: self.target,
                screen_id: self.screen_id,
            },
            anchor: self.anchor,
            geometry: self.geometry,
            tone: self.tone.unwrap_or(if pending {
                GuidanceTone::PendingDecision
            } else {
                GuidanceTone::Guide
            }),
            ttl_ms: self.ttl_ms,
            reduced_motion: self.reduced_motion,
            // The service barrier hides the overlay before every model capture
            // it takes, so marks may show without window-server exclusion.
            require_capture_exclusion: self
                .require_capture_exclusion
                .unwrap_or(protection != MacGuidanceCaptureProtection::ServiceCaptureBarrier),
            authority: if pending {
                GuidanceAuthority::PendingDecisionFeedbackOnly
            } else {
                GuidanceAuthority::GuideOnly
            },
        }
    }
}

impl ServiceDaemon {
    async fn guidance_host(&self, command: GuidanceCommand) -> Result<GuidanceHostReply, String> {
        self.overlay
            .guidance(command, HOST_ROUND_TRIP_TIMEOUT)
            .await
            .map_err(|entry| match entry.details {
                Some(details) => format!("{}: {details}", entry.message),
                None => entry.message,
            })
    }

    /// Clears marks of sessions that went idle. Best effort.
    async fn reap_guidance_sessions(&self) {
        for session_id in self.guidance_sessions.reap(Instant::now()) {
            let _ = self
                .guidance_host(GuidanceCommand::ClearSession {
                    session_id,
                    generation: None,
                    reason: GuidanceClearReason::Expired,
                })
                .await;
        }
    }

    pub(super) async fn handle_mac_guidance(
        &self,
        context: CuaRequestContext,
        action: MacGuidanceAction,
        peer: Option<CuaCancellation>,
    ) -> ServiceResponse {
        let started = Instant::now();
        if !self.backend.supports_mac_cua() {
            return cua_error_response(
                "SKY_CUA_TARGET_UNAVAILABLE",
                "macOS guidance is unavailable on this service",
                Some(&context),
                Some("never"),
            );
        }
        if let Err(message) = context.validate() {
            return cua_error_response(
                "SKY_CUA_INVALID_CONTEXT",
                message,
                Some(&context),
                Some("never"),
            );
        }
        if let Err(message) = action.validate() {
            return cua_error_response(
                "SKY_CUA_INVALID_ARGUMENT",
                message,
                Some(&context),
                Some("never"),
            );
        }
        self.reap_guidance_sessions().await;
        let op = action.op();
        let now = Instant::now();

        // Authenticate before any host command: a refused caller never
        // reaches the overlay host.
        let owned = match &action {
            MacGuidanceAction::Open { .. }
            | MacGuidanceAction::Status {
                session_id: None, ..
            } => None,
            MacGuidanceAction::Upsert {
                session_id,
                caller_token,
                ..
            }
            | MacGuidanceAction::Remove {
                session_id,
                caller_token,
                ..
            }
            | MacGuidanceAction::PendingDecision {
                session_id,
                caller_token,
                ..
            }
            | MacGuidanceAction::ResolveDecision {
                session_id,
                caller_token,
                ..
            }
            | MacGuidanceAction::ClearSession {
                session_id,
                caller_token,
                ..
            }
            | MacGuidanceAction::ClearAll {
                session_id,
                caller_token,
                ..
            }
            | MacGuidanceAction::Close {
                session_id,
                caller_token,
                ..
            } => Some((session_id.clone(), caller_token.as_str())),
            MacGuidanceAction::Status {
                session_id: Some(session_id),
                caller_token,
            } => Some((session_id.clone(), caller_token.as_deref().unwrap_or(""))),
        };
        let mut owner = None;
        if let Some((session_id, caller_token)) = owned {
            match self
                .guidance_sessions
                .authorize(&session_id, caller_token, now)
            {
                Auth::Ok { generation } => owner = Some((session_id, generation)),
                Auth::Unknown => {
                    return cua_error_response(
                        "SKY_CUA_GUIDANCE_UNKNOWN_SESSION",
                        "guidance session is unknown, closed, or expired; open a new one",
                        Some(&context),
                        Some("never"),
                    );
                }
                Auth::NotOwner => {
                    return cua_error_response(
                        "SKY_CUA_GUIDANCE_NOT_OWNER",
                        "caller_token does not own this guidance session",
                        Some(&context),
                        Some("never"),
                    );
                }
            }
        }

        let mut caller_token = None;
        let mut wait_ms = None;
        let mut advance_to = None;
        let mut changed_mark = None;
        let command = match action {
            MacGuidanceAction::Open { idle_ttl_ms } => {
                let idle_ttl = Duration::from_millis(u64::from(
                    idle_ttl_ms.unwrap_or(MAC_GUIDANCE_DEFAULT_IDLE_TTL_MS),
                ));
                let Some((session_id, token)) = self.guidance_sessions.open(idle_ttl, now) else {
                    return cua_error_response(
                        "SKY_CUA_GUIDANCE_SESSION_LIMIT",
                        "too many open guidance sessions; close one first",
                        Some(&context),
                        Some("after_close"),
                    );
                };
                caller_token = Some(token);
                owner = Some((session_id, 1));
                GuidanceCommand::Status
            }
            MacGuidanceAction::Status { .. } => GuidanceCommand::Status,
            MacGuidanceAction::Upsert {
                mark,
                generation,
                wait_ms: wait,
                ..
            } => {
                wait_ms = wait;
                let (session_id, current) = owner.clone().expect("authorized");
                let generation = generation.unwrap_or(current);
                if generation < current {
                    return cua_error_response(
                        "SKY_CUA_GUIDANCE_STALE_GENERATION",
                        format!("generation {generation} is older than the session's {current}"),
                        Some(&context),
                        Some("never"),
                    );
                }
                advance_to = Some(generation);
                changed_mark = Some(mark.id.clone());
                let protection = self.guidance_protection().await;
                GuidanceCommand::UpsertMark {
                    mark: Box::new(MarkChange::from(*mark).into_spec(
                        &session_id,
                        generation,
                        protection,
                    )),
                }
            }
            MacGuidanceAction::PendingDecision {
                mark_id,
                decision_id,
                bounds,
                target,
                screen_id,
                anchor,
                action_hint,
                ttl_ms,
                require_capture_exclusion,
                wait_ms: wait,
                ..
            } => {
                wait_ms = wait;
                changed_mark = Some(mark_id.clone());
                let (session_id, generation) = owner.clone().expect("authorized");
                let protection = self.guidance_protection().await;
                GuidanceCommand::UpsertMark {
                    mark: Box::new(
                        MarkChange {
                            mark_id,
                            target,
                            screen_id,
                            anchor,
                            geometry: GuidanceMarkGeometry::PendingDecision {
                                bounds,
                                decision_id,
                                action_hint,
                            },
                            tone: Some(GuidanceTone::PendingDecision),
                            ttl_ms,
                            reduced_motion: None,
                            require_capture_exclusion,
                        }
                        .into_spec(&session_id, generation, protection),
                    ),
                }
            }
            MacGuidanceAction::Remove {
                mark_id,
                wait_ms: wait,
                ..
            } => {
                wait_ms = wait;
                let (session_id, generation) = owner.clone().expect("authorized");
                GuidanceCommand::RemoveMark {
                    mark_id: store_mark_id(&session_id, &mark_id),
                    session_id,
                    generation,
                    reason: GuidanceClearReason::ExplicitClear,
                }
            }
            MacGuidanceAction::ResolveDecision {
                decision_id,
                outcome,
                wait_ms: wait,
                ..
            } => {
                wait_ms = wait;
                let (session_id, _) = owner.clone().expect("authorized");
                GuidanceCommand::Invalidate {
                    event: GuidanceInvalidationEvent::DecisionResolved {
                        session_id,
                        decision_id,
                        outcome,
                    },
                }
            }
            MacGuidanceAction::ClearSession {
                generation,
                wait_ms: wait,
                ..
            } => {
                wait_ms = wait;
                let (session_id, _) = owner.clone().expect("authorized");
                GuidanceCommand::ClearSession {
                    session_id,
                    generation,
                    reason: GuidanceClearReason::ExplicitClear,
                }
            }
            MacGuidanceAction::ClearAll { wait_ms: wait, .. }
            | MacGuidanceAction::Close { wait_ms: wait, .. } => {
                wait_ms = wait;
                let (session_id, _) = owner.clone().expect("authorized");
                if op == MacGuidanceOp::Close {
                    self.guidance_sessions.close(&session_id);
                }
                GuidanceCommand::ClearSession {
                    session_id,
                    generation: None,
                    reason: GuidanceClearReason::ExplicitClear,
                }
            }
        };

        let command_started = Instant::now();
        let reply = match self.guidance_host(command).await {
            Ok(reply) => reply,
            Err(message) => {
                if op == MacGuidanceOp::Open
                    && let Some((session_id, _)) = &owner
                {
                    self.guidance_sessions.close(session_id);
                }
                return cua_error_response(
                    "SKY_CUA_GUIDANCE_HOST_UNAVAILABLE",
                    message,
                    Some(&context),
                    Some("safe"),
                );
            }
        };
        if op == MacGuidanceOp::Open && !reply.delivered {
            if let Some((session_id, _)) = &owner {
                self.guidance_sessions.close(session_id);
            }
            let detail = reply
                .diagnostics
                .first()
                .map(|entry| entry.message.clone())
                .unwrap_or_else(|| "overlay host did not answer".to_string());
            return cua_error_response(
                "SKY_CUA_GUIDANCE_HOST_UNAVAILABLE",
                format!("guidance overlay host is unavailable: {detail}"),
                Some(&context),
                Some("safe"),
            );
        }
        if reply.ok
            && let (Some(generation), Some((session_id, _))) = (advance_to, &owner)
        {
            self.guidance_sessions.advance(session_id, generation);
        }

        let mut timing = MacGuidanceTiming {
            host_round_trip_us: Some(reply.round_trip_us),
            ..MacGuidanceTiming::default()
        };
        let mut final_reply = reply.clone();
        if let Some(wait) = wait_ms.filter(|wait| *wait > 0 && reply.ok)
            && let Some(target) = reply.status.as_ref().map(|status| status.revision)
        {
            let (presented, latest) = self
                .wait_for_guidance_present(
                    target,
                    Duration::from_millis(u64::from(wait)),
                    peer.as_ref(),
                )
                .await;
            timing.presented = Some(presented);
            if presented {
                timing.present_us = Some(elapsed_us(command_started));
            }
            if let Some(latest) = latest {
                final_reply = latest;
            }
        }

        let session_id = owner.as_ref().map(|(id, _)| id.clone());
        let marks = session_id
            .as_deref()
            .map(|id| own_marks(id, final_reply.status.as_ref()))
            .unwrap_or_default();
        let status = final_reply.status.clone().unwrap_or_default();
        match op {
            MacGuidanceOp::Upsert | MacGuidanceOp::PendingDecision => {
                timing.first_paint_us = marks
                    .iter()
                    .find(|mark| Some(&mark.id) == changed_mark.as_ref())
                    .and_then(|mark| mark.first_paint_us);
            }
            MacGuidanceOp::Remove
            | MacGuidanceOp::ResolveDecision
            | MacGuidanceOp::ClearSession
            | MacGuidanceOp::ClearAll
            | MacGuidanceOp::Close
                if timing.presented == Some(true) && status.active_mark_count == 0 =>
            {
                timing.clear_us = status.last_clear_us;
            }
            _ => {}
        }
        timing.service_us = elapsed_us(started);

        let diagnostics = match session_id.as_deref() {
            Some(id) => scrub(id, reply.diagnostics.clone()),
            None => reply.diagnostics.clone(),
        };
        let generation = match op {
            MacGuidanceOp::Close => None,
            _ => owner.as_ref().map(|(id, current)| {
                self.guidance_sessions
                    .current_generation(id)
                    .unwrap_or(*current)
            }),
        };
        ServiceResponse::MacGuidance {
            session_id: context.session_id,
            turn_id: context.turn_id,
            result: Box::new(MacGuidanceResult {
                op,
                accepted: reply.ok,
                session_id,
                caller_token,
                generation,
                capabilities: final_reply.capabilities.guidance.clone(),
                capture_protection: final_reply.protection,
                host: host_state(&final_reply),
                marks,
                timing,
                diagnostics,
            }),
        }
    }

    async fn guidance_protection(&self) -> MacGuidanceCaptureProtection {
        if let Some(protection) = self
            .overlay
            .cached_guidance_protection(HOST_ROUND_TRIP_TIMEOUT)
            .await
        {
            return protection;
        }
        match self.guidance_host(GuidanceCommand::Status).await {
            Ok(reply) => reply.protection,
            Err(_) => MacGuidanceCaptureProtection::None,
        }
    }

    /// Polls host status until a frame at or after `revision` was presented.
    async fn wait_for_guidance_present(
        &self,
        revision: u64,
        wait: Duration,
        peer: Option<&CuaCancellation>,
    ) -> (bool, Option<GuidanceHostReply>) {
        let deadline = Instant::now() + wait;
        let mut latest = None;
        loop {
            if peer.is_some_and(CuaCancellation::is_cancelled) {
                return (false, latest);
            }
            let Ok(reply) = self.guidance_host(GuidanceCommand::Status).await else {
                return (false, latest);
            };
            let presented = reply
                .status
                .as_ref()
                .is_some_and(|status| status.presented_revision >= revision);
            latest = Some(reply);
            if presented {
                return (true, latest);
            }
            if Instant::now() >= deadline {
                return (false, latest);
            }
            match peer {
                Some(cancel) => {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return (false, latest),
                        () = tokio::time::sleep(PRESENT_POLL) => {}
                    }
                }
                None => tokio::time::sleep(PRESENT_POLL).await,
            }
        }
    }
}

impl GuidanceSessions {
    fn current_generation(&self, session_id: &str) -> Option<u64> {
        self.sessions
            .lock()
            .unwrap()
            .get(session_id)
            .map(|session| session.generation)
    }
}
