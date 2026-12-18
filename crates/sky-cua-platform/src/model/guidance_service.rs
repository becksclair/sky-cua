//! Public, negotiated `mac_guidance` service request (issue #180).
//!
//! Guide-only callers open a guidance session, receive an unguessable
//! `caller_token`, and send bounded mark operations. The service owns the
//! overlay-host scope (`session_id`, `generation`) and namespaces mark IDs, so
//! a caller can never name, overwrite, remove, or clear another session's
//! marks. Nothing here carries input, focus, activation, or sleep-prevention
//! authority: the capability is independent of every mutation grant.

use serde::{Deserialize, Serialize};

use super::{
    DiagnosticEntry, GUIDANCE_MAX_PENDING_DECISION_TTL_MS, GUIDANCE_MAX_TTL_MS,
    GUIDANCE_MIN_TTL_MS, GuidanceAnchor, GuidanceCapabilities, GuidanceClearReason,
    GuidanceMarkGeometry, GuidanceMarkKindTag, GuidanceRect, GuidanceTargetRef, GuidanceTone,
    PendingDecisionOutcome,
};

/// Maximum byte length of a caller-chosen mark or decision ID. The service
/// prefixes mark IDs with the 32-byte session ID before they reach the host.
pub const MAC_GUIDANCE_MAX_MARK_ID_BYTES: usize = 63;
/// Maximum byte length of a guidance `session_id` or `caller_token`.
pub const MAC_GUIDANCE_MAX_TOKEN_BYTES: usize = 96;
/// Maximum time a request may wait for the host to present its change.
pub const MAC_GUIDANCE_MAX_PRESENT_WAIT_MS: u32 = 2_000;
/// Default idle lifetime of a guidance session without any request.
pub const MAC_GUIDANCE_DEFAULT_IDLE_TTL_MS: u32 = 300_000;
/// Minimum and maximum idle lifetime of a guidance session.
pub const MAC_GUIDANCE_MIN_IDLE_TTL_MS: u32 = 1_000;
pub const MAC_GUIDANCE_MAX_IDLE_TTL_MS: u32 = 3_600_000;
/// Maximum concurrently open guidance sessions per service.
pub const MAC_GUIDANCE_MAX_SESSIONS: usize = 16;

/// Caller-supplied mark. Scope (`session_id`, `generation`) and authority are
/// owned by the service and cannot be set here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GuidanceMarkInput {
    pub id: String,
    #[serde(default, skip_serializing_if = "is_default_target")]
    pub target: GuidanceTargetRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_id: Option<String>,
    #[serde(default = "desktop_logical")]
    pub anchor: GuidanceAnchor,
    pub geometry: GuidanceMarkGeometry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<GuidanceTone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reduced_motion: Option<bool>,
    /// `None` lets the service choose: true unless the service's own capture
    /// barrier keeps marks out of model captures (see
    /// [`MacGuidanceCaptureProtection`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_capture_exclusion: Option<bool>,
}

fn desktop_logical() -> GuidanceAnchor {
    GuidanceAnchor::DesktopLogical
}

fn is_default_target(target: &GuidanceTargetRef) -> bool {
    *target == GuidanceTargetRef::default()
}

/// Operations over the `mac.guidance.v1` socket RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
pub enum MacGuidanceAction {
    /// Opens a guidance session and returns its `caller_token`.
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idle_ttl_ms: Option<u32>,
    },
    /// Creates or replaces one of this session's marks.
    Upsert {
        session_id: String,
        caller_token: String,
        mark: Box<GuidanceMarkInput>,
        /// Advances the session generation, superseding older marks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
    /// Removes one of this session's marks.
    Remove {
        session_id: String,
        caller_token: String,
        mark_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
    /// Shows a target while an approval or policy decision is pending.
    /// Feedback only: never input and never evidence that an action ran.
    PendingDecision {
        session_id: String,
        caller_token: String,
        mark_id: String,
        decision_id: String,
        bounds: GuidanceRect,
        #[serde(default, skip_serializing_if = "is_default_target")]
        target: GuidanceTargetRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        screen_id: Option<String>,
        #[serde(default = "desktop_logical")]
        anchor: GuidanceAnchor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        require_capture_exclusion: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
    /// Ends this session's pending-decision marks for `decision_id`.
    ResolveDecision {
        session_id: String,
        caller_token: String,
        decision_id: String,
        outcome: PendingDecisionOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
    /// Clears this session's marks at or below `generation` (all when omitted).
    ClearSession {
        session_id: String,
        caller_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
    /// Clears every mark this caller owns. Never touches another session.
    ClearAll {
        session_id: String,
        caller_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
    /// Reports capabilities and, with a token, this session's marks.
    Status {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller_token: Option<String>,
    },
    /// Clears this session's marks and releases its token.
    Close {
        session_id: String,
        caller_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
    },
}

/// Wire name of a [`MacGuidanceAction`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MacGuidanceOp {
    Open,
    Upsert,
    Remove,
    PendingDecision,
    ResolveDecision,
    ClearSession,
    ClearAll,
    Status,
    Close,
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.trim().len() == value.len()
        && value.len() <= MAC_GUIDANCE_MAX_TOKEN_BYTES
}

fn valid_mark_id(value: &str) -> bool {
    !value.is_empty()
        && value.trim().len() == value.len()
        && value.len() <= MAC_GUIDANCE_MAX_MARK_ID_BYTES
        && !value.chars().any(char::is_control)
}

fn check_owner(session_id: &str, caller_token: &str) -> Result<(), &'static str> {
    if valid_token(session_id) && valid_token(caller_token) {
        Ok(())
    } else {
        Err("session_id and caller_token must be non-empty bounded strings")
    }
}

fn check_wait(wait_ms: Option<u32>) -> Result<(), &'static str> {
    if wait_ms.is_some_and(|wait| wait > MAC_GUIDANCE_MAX_PRESENT_WAIT_MS) {
        return Err("wait_ms must be at most 2000");
    }
    Ok(())
}

fn check_ttl(ttl_ms: Option<u64>, max: u64) -> Result<(), &'static str> {
    if ttl_ms.is_some_and(|ttl| !(GUIDANCE_MIN_TTL_MS..=max).contains(&ttl)) {
        return Err("ttl_ms is outside the allowed guidance lifetime");
    }
    Ok(())
}

impl GuidanceMarkInput {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !valid_mark_id(&self.id) {
            return Err("mark id must be a non-empty string of at most 63 bytes");
        }
        if let GuidanceMarkGeometry::PendingDecision { decision_id, .. } = &self.geometry
            && !valid_mark_id(decision_id)
        {
            return Err("decision_id must be a non-empty string of at most 63 bytes");
        }
        let max_ttl = if self.geometry.kind_tag() == GuidanceMarkKindTag::PendingDecision {
            GUIDANCE_MAX_PENDING_DECISION_TTL_MS
        } else {
            GUIDANCE_MAX_TTL_MS
        };
        check_ttl(self.ttl_ms, max_ttl)
    }
}

impl MacGuidanceAction {
    #[must_use]
    pub fn op(&self) -> MacGuidanceOp {
        match self {
            Self::Open { .. } => MacGuidanceOp::Open,
            Self::Upsert { .. } => MacGuidanceOp::Upsert,
            Self::Remove { .. } => MacGuidanceOp::Remove,
            Self::PendingDecision { .. } => MacGuidanceOp::PendingDecision,
            Self::ResolveDecision { .. } => MacGuidanceOp::ResolveDecision,
            Self::ClearSession { .. } => MacGuidanceOp::ClearSession,
            Self::ClearAll { .. } => MacGuidanceOp::ClearAll,
            Self::Status { .. } => MacGuidanceOp::Status,
            Self::Close { .. } => MacGuidanceOp::Close,
        }
    }

    /// Every operation except `open` and `upsert`/`pending_decision` converges
    /// on repetition; replaying an upsert restarts its lifetime and paint.
    #[must_use]
    pub fn is_idempotent(&self) -> bool {
        matches!(
            self,
            Self::Remove { .. }
                | Self::ResolveDecision { .. }
                | Self::ClearSession { .. }
                | Self::ClearAll { .. }
                | Self::Status { .. }
                | Self::Close { .. }
        )
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Open { idle_ttl_ms } => {
                if idle_ttl_ms.is_some_and(|ttl| {
                    !(MAC_GUIDANCE_MIN_IDLE_TTL_MS..=MAC_GUIDANCE_MAX_IDLE_TTL_MS).contains(&ttl)
                }) {
                    return Err("idle_ttl_ms must be between 1000 and 3600000");
                }
                Ok(())
            }
            Self::Upsert {
                session_id,
                caller_token,
                mark,
                generation,
                wait_ms,
            } => {
                check_owner(session_id, caller_token)?;
                check_wait(*wait_ms)?;
                if *generation == Some(0) {
                    return Err("generation must be at least 1");
                }
                mark.validate()
            }
            Self::Remove {
                session_id,
                caller_token,
                mark_id,
                wait_ms,
            } => {
                check_owner(session_id, caller_token)?;
                check_wait(*wait_ms)?;
                if !valid_mark_id(mark_id) {
                    return Err("mark_id must be a non-empty string of at most 63 bytes");
                }
                Ok(())
            }
            Self::PendingDecision {
                session_id,
                caller_token,
                mark_id,
                decision_id,
                bounds,
                ttl_ms,
                wait_ms,
                ..
            } => {
                check_owner(session_id, caller_token)?;
                check_wait(*wait_ms)?;
                if !valid_mark_id(mark_id) || !valid_mark_id(decision_id) {
                    return Err(
                        "mark_id and decision_id must be non-empty strings of at most 63 bytes",
                    );
                }
                if !bounds.is_valid() {
                    return Err("bounds must be finite with positive width and height");
                }
                check_ttl(*ttl_ms, GUIDANCE_MAX_PENDING_DECISION_TTL_MS)
            }
            Self::ResolveDecision {
                session_id,
                caller_token,
                decision_id,
                wait_ms,
                ..
            } => {
                check_owner(session_id, caller_token)?;
                check_wait(*wait_ms)?;
                if !valid_mark_id(decision_id) {
                    return Err("decision_id must be a non-empty string of at most 63 bytes");
                }
                Ok(())
            }
            Self::ClearSession {
                session_id,
                caller_token,
                generation,
                wait_ms,
            } => {
                check_owner(session_id, caller_token)?;
                check_wait(*wait_ms)?;
                if *generation == Some(0) {
                    return Err("generation must be at least 1");
                }
                Ok(())
            }
            Self::ClearAll {
                session_id,
                caller_token,
                wait_ms,
            }
            | Self::Close {
                session_id,
                caller_token,
                wait_ms,
            } => {
                check_owner(session_id, caller_token)?;
                check_wait(*wait_ms)
            }
            Self::Status {
                session_id,
                caller_token,
            } => match (session_id, caller_token) {
                (None, None) => Ok(()),
                (Some(session_id), Some(caller_token)) => check_owner(session_id, caller_token),
                _ => Err("status takes both session_id and caller_token, or neither"),
            },
        }
    }
}

/// How guidance marks are kept out of model-visible captures (#132).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MacGuidanceCaptureProtection {
    /// The window server excludes overlay surfaces from capture.
    WindowServerExclusion,
    /// The service hides the overlay behind a sequenced barrier before each
    /// model capture it takes.
    ServiceCaptureBarrier,
    /// Neither is available: marks that require exclusion stay hidden.
    #[default]
    None,
}

/// Overlay-host state that affects whether this caller's marks are visible.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacGuidanceHostState {
    pub available: bool,
    pub visible_overlay: bool,
    pub click_through: bool,
    pub capture_hidden: bool,
    pub screen_locked: bool,
    pub permission_lost: bool,
    pub reduced_motion: bool,
    /// Marks from every session, including ones this caller cannot see.
    pub active_mark_count: u32,
}

/// Timing for one request, measured by the service and the overlay host.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacGuidanceTiming {
    /// Service time from request receipt to reply.
    pub service_us: u64,
    /// One overlay-host round trip for the command itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_round_trip_us: Option<u64>,
    /// True once the host presented a frame that includes this change; false
    /// if `wait_ms` elapsed first; absent when the caller did not wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presented: Option<bool>,
    /// Service time from command to the presented frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present_us: Option<u64>,
    /// Host time from mark creation to its first presented frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_paint_us: Option<u64>,
    /// Host time from the last mark leaving to the first empty frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_us: Option<u64>,
}

/// One of this caller's marks, with its caller-chosen ID.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacGuidanceMark {
    pub id: String,
    pub generation: u64,
    pub kind: GuidanceMarkKindTag,
    pub authority: super::GuidanceAuthority,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_reason: Option<GuidanceClearReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_paint_us: Option<u64>,
    pub expires_at_ms: u64,
}

/// Reply to every [`MacGuidanceAction`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MacGuidanceResult {
    pub op: MacGuidanceOp,
    /// False when the overlay host refused the change; see `diagnostics`.
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Returned once, by `open`. Required by every later mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<GuidanceCapabilities>,
    pub capture_protection: MacGuidanceCaptureProtection,
    pub host: MacGuidanceHostState,
    #[serde(default)]
    pub marks: Vec<MacGuidanceMark>,
    pub timing: MacGuidanceTiming,
    #[serde(default)]
    pub diagnostics: Vec<DiagnosticEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GuidanceRect, Point2};
    use serde_json::json;

    fn owner() -> (String, String) {
        ("0123456789abcdef0123456789abcdef".into(), "tok".into())
    }

    #[test]
    fn upsert_defaults_to_desktop_logical_and_rejects_scope_fields() {
        let action: MacGuidanceAction = serde_json::from_value(json!({
            "op": "upsert",
            "session_id": "s",
            "caller_token": "t",
            "mark": {
                "id": "step-1",
                "geometry": { "kind": "point", "position": { "x": 10.0, "y": 20.0 } }
            }
        }))
        .unwrap();
        let MacGuidanceAction::Upsert { mark, .. } = &action else {
            panic!("expected upsert");
        };
        assert_eq!(mark.anchor, GuidanceAnchor::DesktopLogical);
        action.validate().unwrap();

        // A caller cannot smuggle scope or authority into the mark.
        for (field, value) in [
            ("scope", json!({ "session_id": "other", "generation": 1 })),
            ("authority", json!("guide_only")),
        ] {
            let mut raw = json!({
                "op": "upsert",
                "session_id": "s",
                "caller_token": "t",
                "mark": {
                    "id": "step-1",
                    "geometry": { "kind": "point", "position": { "x": 1.0, "y": 1.0 } }
                }
            });
            raw["mark"][field] = value;
            assert!(
                serde_json::from_value::<MacGuidanceAction>(raw).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn validation_bounds_ids_ttl_wait_and_status_pairs() {
        let (session_id, caller_token) = owner();
        let mark = GuidanceMarkInput {
            id: "x".repeat(MAC_GUIDANCE_MAX_MARK_ID_BYTES + 1),
            target: GuidanceTargetRef::default(),
            screen_id: None,
            anchor: GuidanceAnchor::DesktopLogical,
            geometry: GuidanceMarkGeometry::Point {
                position: Point2 { x: 1.0, y: 1.0 },
                radius_px: None,
            },
            tone: None,
            ttl_ms: None,
            reduced_motion: None,
            require_capture_exclusion: None,
        };
        let upsert = |mark: GuidanceMarkInput, wait_ms| MacGuidanceAction::Upsert {
            session_id: session_id.clone(),
            caller_token: caller_token.clone(),
            mark: Box::new(mark),
            generation: None,
            wait_ms,
        };
        assert!(upsert(mark.clone(), None).validate().is_err());
        let short = GuidanceMarkInput {
            id: "ok".into(),
            ..mark.clone()
        };
        assert!(upsert(short.clone(), Some(2_001)).validate().is_err());
        assert!(upsert(short.clone(), Some(2_000)).validate().is_ok());
        let long_ttl = GuidanceMarkInput {
            ttl_ms: Some(GUIDANCE_MAX_TTL_MS + 1),
            ..short
        };
        assert!(upsert(long_ttl, None).validate().is_err());

        let pending = MacGuidanceAction::PendingDecision {
            session_id: session_id.clone(),
            caller_token: caller_token.clone(),
            mark_id: "p".into(),
            decision_id: "d".into(),
            bounds: GuidanceRect {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            },
            target: GuidanceTargetRef::default(),
            screen_id: None,
            anchor: GuidanceAnchor::DesktopLogical,
            action_hint: None,
            ttl_ms: Some(GUIDANCE_MAX_PENDING_DECISION_TTL_MS + 1),
            require_capture_exclusion: None,
            wait_ms: None,
        };
        assert!(pending.validate().is_err());

        let half_status = MacGuidanceAction::Status {
            session_id: Some(session_id),
            caller_token: None,
        };
        assert!(half_status.validate().is_err());
        assert!(
            MacGuidanceAction::Status {
                session_id: None,
                caller_token: None
            }
            .validate()
            .is_ok()
        );
        assert!(
            MacGuidanceAction::Open {
                idle_ttl_ms: Some(10)
            }
            .validate()
            .is_err()
        );

        let (sid, tok) = owner();
        // ClearSession rejects generation 0.
        assert!(
            MacGuidanceAction::ClearSession {
                session_id: sid.clone(),
                caller_token: tok.clone(),
                generation: Some(0),
                wait_ms: None,
            }
            .validate()
            .is_err()
        );
        // Upsert with PendingDecision geometry validates decision_id bounds.
        let bad_decision = GuidanceMarkInput {
            id: "p1".into(),
            target: GuidanceTargetRef::default(),
            screen_id: None,
            anchor: GuidanceAnchor::DesktopLogical,
            geometry: GuidanceMarkGeometry::PendingDecision {
                bounds: GuidanceRect {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                decision_id: "d".repeat(MAC_GUIDANCE_MAX_MARK_ID_BYTES + 1),
                action_hint: None,
            },
            tone: None,
            ttl_ms: None,
            reduced_motion: None,
            require_capture_exclusion: None,
        };
        assert!(bad_decision.validate().is_err());
    }

    #[test]
    fn only_converging_operations_are_idempotent() {
        let (session_id, caller_token) = owner();
        assert!(!MacGuidanceAction::Open { idle_ttl_ms: None }.is_idempotent());
        assert!(
            MacGuidanceAction::ClearAll {
                session_id: session_id.clone(),
                caller_token: caller_token.clone(),
                wait_ms: None,
            }
            .is_idempotent()
        );
        assert!(
            MacGuidanceAction::Status {
                session_id: None,
                caller_token: None,
            }
            .is_idempotent()
        );
        assert_eq!(
            MacGuidanceAction::Close {
                session_id,
                caller_token,
                wait_ms: None
            }
            .op(),
            MacGuidanceOp::Close
        );
    }
}
