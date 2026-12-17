//! Shared wire types for macOS interruptible operator sessions
//! (`mac.operator_session.v1`).
//!
//! These pure data types are shared by `sky-cua-service`, `sky-cua-client`,
//! `sky-cua-mcp`, and the `packages/sky-cua-js` wire contract.

use serde::{Deserialize, Serialize};

use super::{ElementNode, MacSequence, MacSequenceEvidence, MacSequenceStep, MacWindowTarget};

pub const OPERATOR_SESSION_PROTOCOL_VERSION: u16 = 1;
pub const OPERATOR_SESSION_MIN_TTL_MS: u32 = 100;
pub const OPERATOR_SESSION_DEFAULT_TTL_MS: u32 = 60_000;
pub const OPERATOR_SESSION_MAX_TTL_MS: u32 = 600_000;
pub const OPERATOR_SESSION_MAX_POLL_WAIT_MS: u32 = 5_000;
pub const OPERATOR_SESSION_DEFAULT_OPEN_WAIT_MS: u32 = 2_000;
pub const OPERATOR_SESSION_DEFAULT_SETTLE_MS: u32 = 300;
pub const OPERATOR_SESSION_MAX_SETTLE_MS: u32 = 2_000;
pub const OPERATOR_SESSION_MAX_ID_BYTES: usize = 128;

fn default_true() -> bool {
    true
}

/// What a command was planned from. Any change makes earlier commands stale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorBasis {
    pub observation: u64,
    pub intent: u64,
    /// Changes with mutation authority, a pause, a resume and the close.
    pub control: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorCommand {
    /// Increases with every command, including refused ones.
    pub id: u64,
    pub basis: OperatorBasis,
    pub plan: OperatorPlan,
}

/// Each kind runs through the executor that already checks it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OperatorPlan {
    Sequence(MacSequence),
    Press(OperatorPress),
}

/// One checked press. Sequences still need two to four steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorPress {
    pub window: MacWindowTarget,
    pub snapshot_id: String,
    pub step: MacSequenceStep,
}

impl OperatorPlan {
    #[must_use]
    pub fn window(&self) -> &MacWindowTarget {
        match self {
            Self::Sequence(plan) => &plan.window,
            Self::Press(press) => &press.window,
        }
    }

    #[must_use]
    pub fn snapshot_id(&self) -> &str {
        match self {
            Self::Sequence(plan) => &plan.snapshot_id,
            Self::Press(press) => &press.snapshot_id,
        }
    }

    #[must_use]
    pub fn steps(&self) -> &[MacSequenceStep] {
        match self {
            Self::Sequence(plan) => &plan.steps,
            Self::Press(press) => std::slice::from_ref(&press.step),
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Sequence(plan) => plan.validate(),
            Self::Press(press) => {
                if !valid_id(&press.snapshot_id) {
                    return Err("snapshot_id must be a non-empty bounded string");
                }
                press.step.effect.validate()
            }
        }
    }
}

/// What a planner sees of a window. It leaves out values, text, positions and
/// native references.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorControlMap {
    pub window_title: Option<String>,
    pub controls: Vec<OperatorControl>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorControl {
    pub element_index: usize,
    pub role: String,
    pub name: Option<String>,
    pub state_flags: Vec<String>,
    pub semantic_actions: Vec<String>,
}

impl OperatorControlMap {
    #[must_use]
    pub fn new(window_title: Option<&str>, elements: &[ElementNode]) -> Self {
        let control = |node: &ElementNode| OperatorControl {
            element_index: node.element_index,
            role: node.role.clone(),
            name: node.name.clone(),
            state_flags: node.state_flags.clone(),
            semantic_actions: node.semantic_actions.clone(),
        };
        Self {
            window_title: window_title.map(str::to_owned),
            controls: elements.iter().map(control).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorEvent {
    pub v: u16,
    pub session: String,
    pub seq: u64,
    pub event: OperatorEventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum OperatorEventKind {
    /// The session exists and may do nothing yet.
    Begin {
        window: MacWindowTarget,
    },
    /// Commands planned from an earlier basis are stale. After `intent`, the
    /// last `ready` observation still holds unless a command has used it.
    Revision {
        basis: OperatorBasis,
        cause: OperatorRevisionCause,
    },
    /// Planning can start from this snapshot's [`OperatorControlMap`], but the
    /// read has not finished. A command sent before `ready` is refused.
    Planning {
        basis: OperatorBasis,
        snapshot_id: String,
    },
    /// One command planned from this basis may run.
    Ready {
        basis: OperatorBasis,
        appshot_id: String,
        snapshot_id: String,
        early_read_holds: bool,
    },
    /// The command never reached the writer.
    Refused {
        command: u64,
        reason: OperatorRefusal,
    },
    /// One step's effect was read back. The command is done when none remain.
    Verified {
        command: u64,
        step: MacSequenceEvidence,
        remaining: usize,
        /// The proof came after newer intent, so the press may have too.
        after_intent: bool,
    },
    /// Newer intent stopped the command between steps.
    Superseded {
        command: u64,
        verified: Vec<u16>,
        skipped: Vec<u16>,
    },
    Cancelled {
        command: u64,
        reason: OperatorCancelReason,
        verified: Vec<u16>,
        skipped: Vec<u16>,
    },
    /// A press may have happened without proof. The session closes next.
    Unknown {
        command: u64,
        verified: Vec<u16>,
        possible_write: Option<u16>,
        skipped: Vec<u16>,
    },
    Paused {
        reason: OperatorPauseReason,
    },
    /// Always the last event. Native cleanup has finished.
    Closed {
        reason: OperatorCloseReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorRevisionCause {
    Authorized,
    Intent,
    Resumed,
    Revoked,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorRefusal {
    Unsupported,
    NotOwner,
    Duplicate,
    Busy,
    NotReady,
    Stale,
    NoGrant,
    OutOfScope,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorCancelReason {
    Requested,
    /// A pause, stop, revocation or expiry.
    Interrupted,
    Refused,
    Deadline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorPauseReason {
    Requested,
    /// The person used the Mac.
    Activity,
    ObservationFailed,
    /// Nothing can notice the person, so no command may run.
    Unmonitored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorCloseReason {
    Requested,
    /// The person pressed Escape.
    Escape,
    MonitorLost,
    Disconnected,
    Idle,
    Malformed,
    /// Another caller, or a message for another session.
    Foreign,
    UncertainWrite,
}

/// Authority mode chosen when opening a public operator session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorSessionMode {
    /// Immediately grants `Mutation`, `Preview`, and `Guidance` to the local
    /// caller and arms local takeover monitoring.
    #[default]
    Full,
    /// Observes the window without mutation authority, without reserving the
    /// mutation slot, and without arming local takeover.
    ReadOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorSessionPhase {
    Stopped,
    Observing,
    Ready,
    Working,
    Paused,
    Closing,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorProposeStatus {
    Admitted,
    Verified,
    Refused,
    Superseded,
    Cancelled,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorProposeOutcome {
    pub command_id: u64,
    pub status: OperatorProposeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<OperatorRefusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<OperatorCancelReason>,
    #[serde(default)]
    pub verified: Vec<MacSequenceEvidence>,
    #[serde(default)]
    pub skipped: Vec<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub possible_write: Option<u16>,
}

/// Pull-based operations over the `mac.operator_session.v1` socket RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum OperatorSessionAction {
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<MacWindowTarget>,
        #[serde(default)]
        frontmost: bool,
        #[serde(default)]
        mode: OperatorSessionMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_ms: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
        #[serde(default = "default_true")]
        include_controls: bool,
    },
    Poll {
        session_id: String,
        caller_token: String,
        #[serde(default)]
        after_seq: u64,
        #[serde(default)]
        wait_ms: u32,
        #[serde(default = "default_true")]
        include_controls: bool,
    },
    Propose {
        session_id: String,
        caller_token: String,
        command: Box<OperatorCommand>,
        #[serde(default)]
        wait_ms: u32,
        #[serde(default)]
        include_controls: bool,
    },
    Revise {
        session_id: String,
        caller_token: String,
    },
    Cancel {
        session_id: String,
        caller_token: String,
        command_id: u64,
    },
    Pause {
        session_id: String,
        caller_token: String,
    },
    Resume {
        session_id: String,
        caller_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settle_ms: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u32>,
        #[serde(default = "default_true")]
        include_controls: bool,
    },
    Close {
        session_id: String,
        caller_token: String,
    },
}

fn valid_id(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.len() == value.len()
        && value.len() <= OPERATOR_SESSION_MAX_ID_BYTES
}

fn valid_window_target(target: &MacWindowTarget) -> bool {
    (1..=i32::MAX as u32).contains(&target.pid)
        && target
            .window_id
            .parse::<u32>()
            .is_ok_and(|id| id > 0 && id.to_string() == target.window_id)
}

impl OperatorSessionAction {
    #[must_use]
    pub fn is_idempotent(&self) -> bool {
        matches!(self, Self::Poll { .. })
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Open {
                target,
                frontmost,
                ttl_ms,
                wait_ms,
                ..
            } => {
                if target.is_some() == *frontmost {
                    return Err("open requires either an exact target window or frontmost: true");
                }
                if target.as_ref().is_some_and(|t| !valid_window_target(t)) {
                    return Err("target requires a positive decimal window_id and positive pid");
                }
                if let Some(ttl) = *ttl_ms
                    && !(OPERATOR_SESSION_MIN_TTL_MS..=OPERATOR_SESSION_MAX_TTL_MS).contains(&ttl)
                {
                    return Err("ttl_ms must be between 100 and 600000");
                }
                if let Some(wait) = *wait_ms
                    && wait > OPERATOR_SESSION_MAX_POLL_WAIT_MS
                {
                    return Err("wait_ms must be at most 5000");
                }
                Ok(())
            }
            Self::Poll {
                session_id,
                caller_token,
                wait_ms,
                ..
            } => {
                if !valid_id(session_id) || !valid_id(caller_token) {
                    return Err("session_id and caller_token must be non-empty bounded strings");
                }
                if *wait_ms > OPERATOR_SESSION_MAX_POLL_WAIT_MS {
                    return Err("wait_ms must be at most 5000");
                }
                Ok(())
            }
            Self::Propose {
                session_id,
                caller_token,
                wait_ms,
                ..
            } => {
                if !valid_id(session_id) || !valid_id(caller_token) {
                    return Err("session_id and caller_token must be non-empty bounded strings");
                }
                if *wait_ms > OPERATOR_SESSION_MAX_POLL_WAIT_MS {
                    return Err("wait_ms must be at most 5000");
                }
                Ok(())
            }
            Self::Revise {
                session_id,
                caller_token,
            }
            | Self::Pause {
                session_id,
                caller_token,
            }
            | Self::Close {
                session_id,
                caller_token,
            } => {
                if !valid_id(session_id) || !valid_id(caller_token) {
                    return Err("session_id and caller_token must be non-empty bounded strings");
                }
                Ok(())
            }
            Self::Cancel {
                session_id,
                caller_token,
                command_id,
            } => {
                if !valid_id(session_id) || !valid_id(caller_token) {
                    return Err("session_id and caller_token must be non-empty bounded strings");
                }
                if *command_id == 0 {
                    return Err("command_id must be at least 1");
                }
                Ok(())
            }
            Self::Resume {
                session_id,
                caller_token,
                settle_ms,
                wait_ms,
                ..
            } => {
                if !valid_id(session_id) || !valid_id(caller_token) {
                    return Err("session_id and caller_token must be non-empty bounded strings");
                }
                if let Some(settle) = *settle_ms
                    && settle > OPERATOR_SESSION_MAX_SETTLE_MS
                {
                    return Err("settle_ms must be at most 2000");
                }
                if let Some(wait) = *wait_ms
                    && wait > OPERATOR_SESSION_MAX_POLL_WAIT_MS
                {
                    return Err("wait_ms must be at most 5000");
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorSessionResult {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_token: Option<String>,
    pub mode: OperatorSessionMode,
    pub phase: OperatorSessionPhase,
    pub basis: OperatorBasis,
    pub window: MacWindowTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub early_read_holds: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controls: Option<OperatorControlMap>,
    #[serde(default)]
    pub events: Vec<OperatorEvent>,
    pub last_seq: u64,
    #[serde(default)]
    pub missed_events: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propose: Option<OperatorProposeOutcome>,
}
