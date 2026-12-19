//! A single-use capability for a short chain of reversible, named presses.
//! Indices address the original observation only, never a later tree.
use super::{AppStateSnapshot, MacEffect, MacEffectReceipt, MacWindowTarget, WindowTarget};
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
                    && !node.state_flags.iter().any(|f| {
                        matches!(f.as_str(), "offscreen" | "password" | "protection_unknown")
                    })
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinuxSequence {
    pub window: WindowTarget,
    pub snapshot_id: String,
    pub deadline_unix_ms: u64,
    #[serde(default)]
    pub background_only: bool,
    pub reversible_presses: Vec<String>,
    pub steps: Vec<MacSequenceStep>,
}

impl LinuxSequence {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self
            .window
            .window_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
        {
            return Err("linux sequence requires an exact window_id");
        }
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

    /// Ground the plan against the latest target-window snapshot: exact window,
    /// ordinary button role, enabled, not offscreen/password/protection_unknown,
    /// unique by backend_ref and (role, name), and initial title differs from step 0.
    #[must_use]
    pub fn grounded(&self, snapshot: &AppStateSnapshot) -> bool {
        let Some(expected_window_id) = self
            .window
            .window_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return false;
        };
        let Some(focused) = snapshot.focused_app.as_ref() else {
            return false;
        };
        if focused.window_handle.as_deref() != Some(expected_window_id) {
            return false;
        }
        if let Some(pid) = self.window.pid
            && focused.pid != Some(pid)
        {
            return false;
        }
        if let Some(app_id) = self
            .window
            .app_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let matches_app_id = focused.app_id.eq_ignore_ascii_case(app_id)
                || focused
                    .desktop_file_id
                    .as_deref()
                    .is_some_and(|desktop_id| desktop_id.eq_ignore_ascii_case(app_id));
            if !matches_app_id {
                return false;
            }
        }
        let title = focused.window_title.as_deref();
        title.is_some_and(|t| (1..=256).contains(&t.len()))
            && self.steps.first().is_some_and(|step| step.title() != title)
            && self.steps.iter().all(|step| {
                let Some(node) = snapshot.elements.get(step.element_index) else {
                    return false;
                };
                let Some(backend_ref) = node
                    .backend_ref
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                else {
                    return false;
                };
                let valid_bounds = node.bounds.as_ref().is_some_and(|bounds| {
                    bounds.x.is_finite()
                        && bounds.y.is_finite()
                        && bounds.width.is_finite()
                        && bounds.height.is_finite()
                        && bounds.width > 0.0
                        && bounds.height > 0.0
                });
                node.element_index == step.element_index
                    && matches!(
                        node.role.trim().to_ascii_lowercase().as_str(),
                        "button" | "push button"
                    )
                    && node
                        .name
                        .as_ref()
                        .is_some_and(|name| self.reversible_presses.contains(name))
                    && valid_bounds
                    && !node
                        .text
                        .as_ref()
                        .is_some_and(|text| text.content_suppressed)
                    && node.semantic_actions.iter().any(|action| {
                        matches!(
                            action.trim().to_ascii_lowercase().as_str(),
                            "click" | "press" | "activate"
                        )
                    })
                    && node
                        .state_flags
                        .iter()
                        .any(|f| f.trim().eq_ignore_ascii_case("enabled"))
                    && !node.state_flags.iter().any(|f| {
                        matches!(
                            f.trim().to_ascii_lowercase().as_str(),
                            "offscreen" | "password" | "protection_unknown" | "protected"
                        )
                    })
                    && snapshot
                        .elements
                        .iter()
                        .filter(|n| {
                            n.backend_ref.as_deref() == Some(backend_ref)
                                || (n.role.trim().eq_ignore_ascii_case(node.role.trim())
                                    && n.name == node.name)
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

#[test]
fn linux_sequence_contract_validates_and_grounds_with_macos_strictness() {
    use super::test_support::app_state_snapshot;
    use super::{CoordinateSpace, ElementNode, FocusedApp, RectF, ServiceRequest, ServiceResponse};
    use serde_json::{from_value, json, to_value};

    let req_json = json!({
        "type": "linux_sequence",
        "context": { "session_id": "s1", "turn_id": "t1" },
        "plan": {
            "window": { "window_id": "win-1", "pid": 42, "app_id": "org.example.App" },
            "snapshot_id": "snap-1",
            "deadline_unix_ms": 1800000000000u64,
            "background_only": false,
            "reversible_presses": ["North", "South"],
            "steps": [
                { "id": 1, "element_index": 0, "effect": { "kind": "window_title", "expected": "North" } },
                { "id": 2, "element_index": 1, "effect": { "kind": "window_title", "expected": "South" } }
            ]
        }
    });
    let request: ServiceRequest = from_value(req_json.clone()).unwrap();
    assert!(!request.is_idempotent());
    assert_eq!(to_value(&request).unwrap(), req_json);

    let resp_json = json!({
        "type": "linux_sequence",
        "snapshot_id": "snap-1",
        "receipt": {
            "stop": "complete",
            "verified": [
                {
                    "id": 1,
                    "elapsed_us": 1000,
                    "effect": {
                        "outcome": "verified",
                        "possible_write": true,
                        "revision": 1,
                        "reads": 1,
                        "fallback_reads": 0
                    }
                }
            ],
            "last_possible_write": 1,
            "skipped": [],
            "revision": 1
        }
    });
    let response: ServiceResponse = from_value(resp_json.clone()).unwrap();
    assert_eq!(to_value(&response).unwrap(), resp_json);

    let mut bad_unknown = req_json.clone();
    bad_unknown["plan"]["extra"] = json!("nope");
    assert!(from_value::<ServiceRequest>(bad_unknown).is_err());

    let ServiceRequest::LinuxSequence { plan, .. } = request else {
        unreachable!();
    };
    plan.validate().unwrap();

    // Missing window_id rejected
    let mut missing_window = (*plan).clone();
    missing_window.window.window_id = None;
    assert!(missing_window.validate().is_err());

    // Step count bounds (1 or 5 rejected)
    let mut one_step = (*plan).clone();
    one_step.steps.truncate(1);
    assert!(one_step.validate().is_err());

    // Consecutive identical expected titles rejected
    let mut same_title = (*plan).clone();
    same_title.steps[1].effect = MacEffect::WindowTitle {
        expected: "North".into(),
    };
    assert!(same_title.validate().is_err());

    // Duplicate step IDs rejected
    let mut dup_id = (*plan).clone();
    dup_id.steps[1].id = 1;
    assert!(dup_id.validate().is_err());

    // Non-window-title effect rejected
    let mut non_title = (*plan).clone();
    non_title.steps[1].effect = MacEffect::Selected {
        element_index: 1,
        expected: true,
    };
    assert!(non_title.validate().is_err());

    // Grounding against a Linux AT-SPI snapshot (push button + activate)
    let mut snap = app_state_snapshot();
    snap.snapshot_id = "snap-1".into();
    snap.focused_app = Some(FocusedApp {
        app_id: "org.example.App".into(),
        name: "Example".into(),
        pid: Some(42),
        desktop_file_id: None,
        app_user_model_id: None,
        window_handle: Some("win-1".into()),
        toolkit_guess: Some("GTK".into()),
        window_title: Some("Start".into()),
        display: None,
    });
    let make_btn = |index: usize, name: &str, role: &str, action: &str| ElementNode {
        element_index: index,
        parent_index: None,
        role: role.into(),
        name: Some(name.into()),
        description: None,
        value: None,
        text: None,
        numeric_value: None,
        supports_editable_text: false,
        state_flags: vec!["enabled".into(), "showing".into()],
        semantic_actions: vec![action.into()],
        bounds: Some(RectF {
            x: 10.0,
            y: 10.0,
            width: 80.0,
            height: 30.0,
            space: CoordinateSpace::DesktopLogical,
        }),
        backend_ref: Some(format!(":1.42:/org/a11y/atspi/accessible/{index}")),
    };
    snap.elements = vec![
        make_btn(0, "North", "push button", "activate"),
        make_btn(1, "South", "button", "click"),
    ];
    assert!(plan.grounded(&snap));

    // Wrong role rejected (toggle button is not an ordinary button)
    let mut wrong_role = snap.clone();
    wrong_role.elements[0].role = "toggle button".into();
    assert!(!plan.grounded(&wrong_role));

    // Offscreen / password / protection_unknown rejected
    for flag in ["offscreen", "password", "protection_unknown", "protected"] {
        let mut unsafe_snap = snap.clone();
        unsafe_snap.elements[0].state_flags.push(flag.into());
        assert!(
            !plan.grounded(&unsafe_snap),
            "expected {flag} to fail grounding"
        );
    }

    // Disabled rejected
    let mut disabled = snap.clone();
    disabled.elements[0].state_flags.retain(|f| f != "enabled");
    assert!(!plan.grounded(&disabled));

    // Initial title matching step 0 expected title rejected
    let mut already_at_title = snap.clone();
    already_at_title.focused_app.as_mut().unwrap().window_title = Some("North".into());
    assert!(!plan.grounded(&already_at_title));

    // Wrong window handle rejected
    let mut wrong_window = snap.clone();
    wrong_window.focused_app.as_mut().unwrap().window_handle = Some("win-2".into());
    assert!(!plan.grounded(&wrong_window));

    // Case-insensitive protected/offscreen flags rejected, and mixed-case enabled accepted
    for flag in ["OFFSCREEN", "Password", "Protection_Unknown", " Protected "] {
        let mut mixed_case_unsafe = snap.clone();
        mixed_case_unsafe.elements[0].state_flags.push(flag.into());
        assert!(
            !plan.grounded(&mixed_case_unsafe),
            "expected case-insensitive {flag:?} to fail grounding"
        );
    }
    let mut mixed_case_enabled = snap.clone();
    mixed_case_enabled.elements[0].state_flags = vec!["ENABLED".into(), "showing".into()];
    assert!(plan.grounded(&mixed_case_enabled));

    // Suppressed text readback rejected
    let mut suppressed = snap.clone();
    suppressed.elements[0].text = Some(super::ElementTextReadback {
        character_count: 6,
        caret_offset: None,
        content: None,
        content_suppressed: true,
        truncated: false,
        selections: Vec::new(),
    });
    assert!(!plan.grounded(&suppressed));

    // Blank or whitespace-only backend_ref rejected
    for blank in [None, Some(String::new()), Some("   ".to_string())] {
        let mut blank_ref = snap.clone();
        blank_ref.elements[0].backend_ref = blank;
        assert!(!plan.grounded(&blank_ref));
    }
}
