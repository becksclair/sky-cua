//! Version 1 of the internal operator conversation: one JSON object per line,
//! host messages in and session events out. `transcript-v1.json` shows one
//! complete session.
//!
//! No message grants or resumes authority. That needs [`super::Consent`].
use serde::{Deserialize, Serialize};
#[cfg(test)]
pub use sky_cua_platform::model::operator_session::OperatorControl as Control;
pub use sky_cua_platform::model::operator_session::{
    OPERATOR_SESSION_PROTOCOL_VERSION as VERSION, OperatorBasis as Basis,
    OperatorCancelReason as CancelReason, OperatorCloseReason as CloseReason,
    OperatorCommand as Command, OperatorControlMap as ControlMap, OperatorEvent as Event,
    OperatorEventKind as Kind, OperatorPauseReason as PauseReason, OperatorPlan as Plan,
    OperatorPress as Press, OperatorRefusal as Refusal, OperatorRevisionCause as Cause,
};

pub(super) const MAX_MESSAGE_BYTES: usize = 64 * 1024;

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
