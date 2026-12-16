//! What a desktop AppShot was read against, and how far it can be reused.

use serde::{Deserialize, Serialize};

use super::RectF;

/// Whether pixels and semantics were corroborated as one state. This never
/// authorizes input.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObservationConfidence {
    /// The image matched a fresh preview frame, the window did not repaint and
    /// a second Accessibility read agreed. This bounds a mismatch. It does not
    /// prove an atomic sample.
    Verified,
    /// No proof of agreement. `causes` says what was missing.
    Unverified,
}

/// The most an observation can support, whatever its confidence. Input also
/// needs the latest AppShot.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObservationReuse {
    /// Check the live target again before every input.
    Revalidate,
    /// Supports no input.
    ReadOnly,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ObservationCause {
    /// The service process that took the observation is gone.
    ServiceChanged,
    /// A privacy grant or the login session changed.
    AuthorityChanged,
    /// The process exited, or its ID now names another process.
    OwnerChanged,
    /// The window closed, moved or was resized.
    WindowChanged,
    /// A sheet, popover or dialog opened, closed, moved or was replaced.
    AttachmentsChanged,
    AttachmentsUnconfirmed,
    DisplaysChanged,
    FocusChanged,
    /// No window preview was live, so a repaint could go unnoticed.
    FrameFenceUnavailable,
    /// The window repainted during the read.
    FrameChanged,
    /// The preview could not confirm that the window stayed unchanged.
    FrameUnconfirmed,
    /// The image may still show the state before an earlier input to this
    /// application. Either that input never returned success, or a preview was
    /// live and no later frame followed a readback of its effect.
    EffectUnconfirmed,
    SemanticsUnavailable,
    SemanticsPartial,
    SemanticsChanged,
    /// Nothing confirmed that the Accessibility tree stayed the same.
    SemanticsUnconfirmed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObservationStatus {
    pub confidence: ObservationConfidence,
    pub reuse: ObservationReuse,
    /// Why the observation is unverified. Empty when it is verified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causes: Vec<ObservationCause>,
    /// One entry for each read discarded before this one. Input is never retried.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<ObservationCause>,
    /// Digest of the window image before Sky drew its cursor on it. Present only
    /// when the drawn cursor is the one reason for `FrameUnconfirmed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undrawn_frame_sha256: Option<String>,
}

/// The state one read was taken against. Held by the service, never sent to a
/// caller. The snapshot's capture keeps the image crop and scale separately,
/// because a popover can extend past `frame`.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservationMark {
    /// Distinguishes service processes.
    pub service: u64,
    pub authority: ObservationAuthority,
    pub pid: u32,
    /// Start time, so a reused PID is a different owner.
    pub started_at: u64,
    pub window_id: u32,
    pub frame: RectF,
    pub focused: bool,
    /// Every on-screen surface of the process, including sheets and popovers.
    pub surfaces: Vec<ObservationSurface>,
    pub displays: Vec<ObservationDisplay>,
    /// Changes whenever a live preview of this window repaints or is interrupted.
    pub repaint: Option<(u64, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservationAuthority {
    /// Counts observed changes, so a grant that was withdrawn and returned
    /// between two samples that saw it still differs.
    pub epoch: u64,
    pub accessibility: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservationSurface {
    pub window_id: u32,
    pub frame: RectF,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservationDisplay {
    pub display_id: String,
    pub frame: Option<RectF>,
    pub scale: Option<f64>,
}

impl ObservationMark {
    /// The change that ends any claim `self` had on `now`, if there is one.
    /// `None` for `now` means the window or its process has gone.
    #[must_use]
    pub fn lost(&self, now: Option<&Self>) -> Option<ObservationCause> {
        let Some(now) = now else {
            return Some(ObservationCause::WindowChanged);
        };
        if self.service != now.service {
            Some(ObservationCause::ServiceChanged)
        } else if self.authority != now.authority {
            Some(ObservationCause::AuthorityChanged)
        } else if (self.pid, self.started_at) != (now.pid, now.started_at) {
            Some(ObservationCause::OwnerChanged)
        } else if self.window_id != now.window_id {
            Some(ObservationCause::WindowChanged)
        } else if self.displays != now.displays {
            Some(ObservationCause::DisplaysChanged)
        } else {
            None
        }
    }
}

/// What a backend learned after a read finished.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservationClose {
    pub now: Option<ObservationMark>,
    pub attachments: Evidence,
    pub pixels: Evidence,
    pub semantics: Evidence,
    /// An input to this application has finished, but nothing observed its
    /// effect. Matching pixels and semantics may both predate it.
    pub effect_pending: bool,
}

/// `Missing` means the check did not run. `Unconfirmed` means it ran without
/// an answer. Neither is ever treated as unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    Unchanged,
    Changed,
    Unconfirmed,
    Missing,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_omits_empty_lists_and_round_trips() {
        let status = ObservationStatus {
            confidence: ObservationConfidence::Unverified,
            reuse: ObservationReuse::Revalidate,
            causes: vec![ObservationCause::FrameFenceUnavailable],
            rejected: vec![],
            undrawn_frame_sha256: None,
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "confidence": "unverified",
                "reuse": "revalidate",
                "causes": ["frame_fence_unavailable"],
            })
        );
        assert_eq!(
            serde_json::from_value::<ObservationStatus>(value).unwrap(),
            status
        );
    }
}
