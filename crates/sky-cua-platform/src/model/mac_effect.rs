//! Evidence for a single attempted Mac mutation. Never returns observed content.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MacEffect {
    WindowTitle {
        expected: String,
    },
    Value {
        element_index: usize,
        expected: String,
    },
    Selected {
        element_index: usize,
        expected: bool,
    },
}

// An explicit null must never silently downgrade to an unchecked write.
pub(super) fn present<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<MacEffect>, D::Error> {
    MacEffect::deserialize(d).map(Some)
}

impl MacEffect {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::WindowTitle { expected } | Self::Value { expected, .. }
                if !(1..=256).contains(&expected.len()) =>
            {
                Err("Expected effect text must be 1 to 256 UTF-8 bytes")
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MacEffectOutcome {
    Verified,
    AlreadyAtBoundary,
    Refused,
    Pending,
    Unknown,
    NoPredicate,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacEffectReceipt {
    pub outcome: MacEffectOutcome,
    pub possible_write: bool,
    /// Serial of the last targeted read. Never an actionable snapshot.
    pub revision: u64,
    pub reads: u32,
    pub fallback_reads: u32,
}

impl MacEffectReceipt {
    pub fn consistent_with(&self, action: &super::ActionOutcome) -> bool {
        self.possible_write
            && self.fallback_reads <= self.reads
            && match self.outcome {
                MacEffectOutcome::Verified => {
                    action.success
                        && action.code == "Completed"
                        && self.reads > 0
                        && self.revision > 0
                }
                MacEffectOutcome::Unknown => {
                    !action.success && action.code == "SKY_CUA_ACTION_OUTCOME_UNKNOWN"
                }
                _ => false,
            }
    }
}
