//! Version 1 of the internal operator conversation: one JSON object per line,
//! host messages in and session events out. `transcript-v1.json` shows one
//! complete session.
//!
//! No message grants or resumes authority. That needs [`super::Consent`].
use serde::{Deserialize, Serialize};
use sky_cua_platform::model::{
    ElementNode, MacSequence, MacSequenceEvidence, MacSequenceStep, MacWindowTarget,
};

pub const VERSION: u16 = 1;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// What a command was planned from. Any change makes earlier commands stale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Basis {
    pub observation: u64,
    pub intent: u64,
    /// Changes with mutation authority, a pause, a resume and the close.
    pub control: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    /// Increases with every command, including refused ones.
    pub id: u64,
    pub basis: Basis,
    pub plan: Plan,
}

/// Each kind runs through the executor that already checks it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Plan {
    Sequence(MacSequence),
    Press(Press),
}

/// One checked press. Sequences still need two to four steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Press {
    pub window: MacWindowTarget,
    pub snapshot_id: String,
    pub step: MacSequenceStep,
}

impl Plan {
    pub fn window(&self) -> &MacWindowTarget {
        match self {
            Self::Sequence(plan) => &plan.window,
            Self::Press(press) => &press.window,
        }
    }

    pub fn snapshot_id(&self) -> &str {
        match self {
            Self::Sequence(plan) => &plan.snapshot_id,
            Self::Press(press) => &press.snapshot_id,
        }
    }

    pub fn steps(&self) -> &[MacSequenceStep] {
        match self {
            Self::Sequence(plan) => &plan.steps,
            Self::Press(press) => std::slice::from_ref(&press.step),
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Sequence(plan) => plan.validate(),
            Self::Press(press) => press.step.effect.validate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub v: u16,
    pub session: String,
    pub body: Body,
}

// Serde ignores extra fields on a tagged unit variant, so none is a unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Body {
    /// The user's intent changed. The host keeps its content.
    Revise {},
    Propose {
        command: Box<Command>,
    },
    Cancel {
        command: u64,
    },
    Pause {},
    Stop {},
}

/// What a planner sees of a window. It leaves out values, text, positions and
/// native references.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlMap {
    pub window_title: Option<String>,
    pub controls: Vec<Control>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub element_index: usize,
    pub role: String,
    pub name: Option<String>,
    pub state_flags: Vec<String>,
    pub semantic_actions: Vec<String>,
}

impl ControlMap {
    pub fn new(window_title: Option<&str>, elements: &[ElementNode]) -> Self {
        let control = |node: &ElementNode| Control {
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
pub struct Event {
    pub v: u16,
    pub session: String,
    pub seq: u64,
    pub event: Kind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Kind {
    /// The session exists and may do nothing yet.
    Begin {
        window: MacWindowTarget,
    },
    /// Commands planned from an earlier basis are stale. After `intent`, the
    /// last `ready` observation still holds unless a command has used it.
    Revision {
        basis: Basis,
        cause: Cause,
    },
    /// Planning can start from this snapshot's [`ControlMap`], but the read
    /// has not finished. A command sent before `ready` is refused.
    Planning {
        basis: Basis,
        snapshot_id: String,
    },
    /// One command planned from this basis may run.
    Ready {
        basis: Basis,
        appshot_id: String,
        snapshot_id: String,
        /// True: the controls of the last `planning` event come from the same
        /// read as this observation, and the daemon saw nothing in that read
        /// contradict them. That does not prove that the window has not
        /// changed since. A plan made from them can be sent with the basis it
        /// was planned from. Never copy a newer basis onto it: if `revise`
        /// came in between, the plan is stale even though this is true.
        ///
        /// False: plan again. The earlier plan is stale.
        early_read_holds: bool,
    },
    /// The command never reached the writer.
    Refused {
        command: u64,
        reason: Refusal,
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
        reason: CancelReason,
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
        reason: PauseReason,
    },
    /// Always the last event. Native cleanup has finished.
    Closed {
        reason: CloseReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    Authorized,
    Intent,
    Resumed,
    Revoked,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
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
pub enum CancelReason {
    Requested,
    /// A pause, stop, revocation or expiry.
    Interrupted,
    Refused,
    Deadline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    Requested,
    /// The person used the Mac.
    Activity,
    ObservationFailed,
    /// Nothing can notice the person, so no command may run.
    Unmonitored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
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

#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

/// Holds bytes until a whole line has arrived. A line that never ends is
/// never parsed, so a cut-off command cannot run.
#[derive(Debug, Default, PartialEq)]
pub struct Intake(Vec<u8>);

impl Intake {
    pub fn extend(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    pub fn take(&mut self) -> Option<Result<Message, Malformed>> {
        let end = self.0.iter().position(|byte| *byte == b'\n');
        if end.unwrap_or(self.0.len()) > MAX_MESSAGE_BYTES {
            self.0.clear();
            return Some(Err(Malformed));
        }
        let line: Vec<u8> = self.0.drain(..=end?).collect();
        Some(
            serde_json::from_slice::<Message>(&line)
                .ok()
                .filter(|message| message.v == VERSION)
                .ok_or(Malformed),
        )
    }
}
