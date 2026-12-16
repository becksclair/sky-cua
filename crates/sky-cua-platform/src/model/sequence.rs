//! A single-use capability for a short chain of reversible, named presses.
//! Indices address the original observation only, never a later tree.
use super::{AppStateSnapshot, MacEffect, MacEffectReceipt, MacWindowTarget};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacSequence {
    pub window: MacWindowTarget,
    pub snapshot_id: String,
    pub deadline_unix_ms: u64,
    pub background_only: bool,
    pub reversible_presses: Vec<String>,
    pub steps: Vec<MacSequenceStep>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacSequenceStep {
    pub id: u16,
    pub element_index: usize,
    pub effect: MacEffect,
}

impl MacSequenceStep {
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        match &self.effect {
            MacEffect::WindowTitle { expected } => Some(expected),
            _ => None,
        }
    }
}

impl MacSequence {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(2..=4).contains(&self.steps.len())
            || !(1..=self.steps.len()).contains(&self.reversible_presses.len())
            || !(1..=128).contains(&self.snapshot_id.len())
        {
            return Err("expected two to four steps and a bounded allowlist");
        }
        for (i, name) in self.reversible_presses.iter().enumerate() {
            if name.trim().is_empty()
                || name.len() > 256
                || self.reversible_presses[..i].contains(name)
            {
                return Err("invalid reversible press allowlist");
            }
        }
        for (i, step) in self.steps.iter().enumerate() {
            step.effect.validate()?;
            if self.steps[..i].iter().any(|s| s.id == step.id)
                || step.title().is_none()
                || (i > 0 && step.title() == self.steps[i - 1].title())
            {
                return Err("expected distinct step IDs and a changing window title");
            }
        }
        Ok(())
    }

    /// The caller attests which controls are reversible without further approval.
    /// Require an exact, unique name and observed operation for the entire plan.
    #[must_use]
    pub fn grounded(&self, snapshot: &AppStateSnapshot) -> bool {
        let title = snapshot
            .focused_app
            .as_ref()
            .and_then(|a| a.window_title.as_deref());
        title.is_some_and(|t| (1..=256).contains(&t.len()))
            && self.steps.first().is_some_and(|step| step.title() != title)
            && self.steps.iter().all(|step| {
                let Some(node) = snapshot.elements.get(step.element_index) else {
                    return false;
                };
                node.element_index == step.element_index
                    && node.role == "button"
                    && node
                        .name
                        .as_ref()
                        .is_some_and(|name| self.reversible_presses.contains(name))
                    && node.backend_ref.is_some()
                    && node.bounds.is_some()
                    && node.semantic_actions.iter().any(|a| a == "click")
                    && node.state_flags.iter().any(|f| f == "enabled")
                    && !node
                        .state_flags
                        .iter()
                        .any(|f| matches!(f.as_str(), "offscreen" | "password"))
                    && snapshot
                        .elements
                        .iter()
                        .filter(|n| {
                            n.backend_ref == node.backend_ref
                                || (n.role == node.role && n.name == node.name)
                        })
                        .count()
                        == 1
            })
    }
}

/// Internal, borrowed state for one guarded dispatch. No caller-supplied baseline.
pub struct MacSequenceDispatch<'a> {
    pub plan: &'a MacSequence,
    pub snapshot: &'a AppStateSnapshot,
    pub position: usize,
    /// Original retained object linked from the window before the first press.
    /// This is private to the executor, never a live index or a wire field.
    pub title_label: &'a mut Option<usize>,
    pub deadline: std::time::Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MacSequenceStop {
    Complete,
    Refused,
    Cancelled,
    Deadline,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacSequenceEvidence {
    pub id: u16,
    pub elapsed_us: u64,
    pub effect: MacEffectReceipt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacSequenceReceipt {
    pub stop: MacSequenceStop,
    pub verified: Vec<MacSequenceEvidence>,
    pub last_possible_write: Option<u16>,
    pub skipped: Vec<u16>,
    /// Latest verified read serial. Never an actionable observation.
    pub revision: Option<u64>,
}

#[test]
fn sequence_contract_round_trips_and_rejects_unbounded_or_ambiguous_plans() {
    use super::{ServiceRequest, ServiceResponse};
    use serde_json::{Value, from_value, json, to_value};
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/mac-sequence-v1.json")).unwrap();
    let frame = &fixture["request"];
    let request: ServiceRequest = from_value(frame.clone()).unwrap();
    assert!(!request.is_idempotent());
    assert_eq!(to_value(&request).unwrap(), *frame);
    let response: ServiceResponse = from_value(fixture["response"].clone()).unwrap();
    assert_eq!(to_value(response).unwrap(), fixture["response"]);
    for key in [
        "window",
        "script",
        "operation",
        "repeat",
        "prior_title",
        "background_only",
    ] {
        let mut bad = frame.clone();
        bad["plan"]["steps"][3][key] = json!("foreign");
        assert!(from_value::<ServiceRequest>(bad).is_err());
    }
    let ServiceRequest::MacSequence { mut plan, .. } = request else {
        unreachable!()
    };
    plan.validate().unwrap();
    let valid = plan.clone();
    for count in [0, 1, 5] {
        plan.steps.resize(count, valid.steps[0].clone());
        assert!(plan.validate().is_err());
    }
    for (field, value) in [
        ("/steps/3/id", json!(12)),
        ("/steps/3/effect/expected", json!("South")),
        ("/steps/3/effect/expected", json!("é".repeat(129))),
        ("/reversible_presses/3", json!("North")),
        (
            "/steps/3/effect",
            json!({"kind":"selected","element_index":2,"expected":true}),
        ),
    ] {
        let mut bad = frame["plan"].clone();
        *bad.pointer_mut(field).unwrap() = value;
        assert!(from_value::<MacSequence>(bad).unwrap().validate().is_err());
    }
}
