//! Checked macOS presses: single-step and bounded multi-step (`steps`).
//! Uses the same session-scoped Mac AppShot and cancellable transport as drag_between.
use std::fmt::Write as _;

use super::post_action::{
    CaptureWindowSpec, CapturedWindow, ControlLocator, PostActionTarget, PostActionWaitPolicy,
    RecordedDesktopObservation, SequenceEligibilityRequest, SingleCaptureOutcome,
    attach_captured_observation, attach_post_action_observation, attach_unavailable_observation,
    capture_exact_window, default_include_observation, is_uncertain_outcome_code,
};
use super::*;
use sky_cua_platform::model::{
    CuaRequestContext, MacEffect, MacEffectOutcome, MacEffectReceipt, MacOperation, MacSequence,
    MacSequenceReceipt, MacSequenceStep, MacSequenceStop, MacWindowTarget,
};

const SINGLE_PRESS_DEADLINE_MS: u32 = 1_500;
const SEQUENCE_DEADLINE_MS: u32 = 4_500;
const STEPS_TOTAL_BUDGET_MS: u64 = 10_000;
const MAX_STEP_CAPTURE_DEADLINE_MS: u64 = 5_000;
const MAX_PRESS_STEPS: usize = 4;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PressStepInput {
    element_index: usize,
    effect: MacEffect,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PressArgs {
    pid: u32,
    window_id: String,
    appshot_id: String,
    snapshot_id: String,
    element_index: Option<usize>,
    effect: Option<MacEffect>,
    steps: Option<Vec<PressStepInput>>,
    #[serde(default)]
    reversible: Option<bool>,
    #[serde(default)]
    background_only: bool,
    #[serde(default = "default_include_observation")]
    include_observation: bool,
}

struct WindowShotRef {
    pid: u32,
    window_id: String,
    appshot_id: String,
    snapshot_id: String,
}

impl WindowShotRef {
    fn to_post_action_target(&self) -> PostActionTarget {
        PostActionTarget {
            appshot_id: self.appshot_id.clone(),
            snapshot_id: Some(self.snapshot_id.clone()),
            explicit_pid: Some(self.pid),
            explicit_window_id: Some(self.window_id.clone()),
            cross_window_note: None,
            background_only: false,
        }
    }
}

enum PressAttempt {
    Verified {
        outcome: Box<ActionOutcome>,
        receipt: MacEffectReceipt,
    },
    Unknown {
        code: String,
        message: String,
        outcome: Option<Box<ActionOutcome>>,
        receipt: Option<MacEffectReceipt>,
    },
    Refused {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepsRoute {
    Sequence,
    CheckedPresses,
}

impl StepsRoute {
    fn as_str(self) -> &'static str {
        match self {
            Self::Sequence => "sequence",
            Self::CheckedPresses => "checked_presses",
        }
    }
}

struct StepsOptions {
    reversible: bool,
    include_observation: bool,
}

struct ExpectedSequenceReply<'a> {
    session_id: &'a str,
    turn_id: &'a str,
    snapshot_id: &'a str,
    step_ids: &'a [u16],
}

struct ActualSequenceReply<'a> {
    session_id: &'a str,
    turn_id: &'a str,
    snapshot_id: &'a str,
    receipt: &'a MacSequenceReceipt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Verified,
    Unknown,
    Refused,
    NotStarted,
}

impl StepStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Unknown => "unknown",
            Self::Refused => "refused",
            Self::NotStarted => "not_started",
        }
    }
}

struct StepReport {
    step: usize,
    element_index: usize,
    status: StepStatus,
    code: Option<String>,
    message: Option<String>,
    effect: Option<MacEffectReceipt>,
}

impl StepReport {
    fn not_started(step: usize, element_index: usize) -> Self {
        Self {
            step,
            element_index,
            status: StepStatus::NotStarted,
            code: None,
            message: None,
            effect: None,
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("step".into(), json!(self.step));
        obj.insert("element_index".into(), json!(self.element_index));
        obj.insert("status".into(), json!(self.status.as_str()));
        if let Some(code) = &self.code {
            obj.insert("code".into(), json!(code));
        }
        if let Some(message) = &self.message {
            obj.insert("message".into(), json!(message));
        }
        if let Some(effect) = &self.effect {
            obj.insert("effect".into(), json!(effect));
        }
        Value::Object(obj)
    }
}

struct StepLocators {
    control: ControlLocator,
    effect_target: Option<ControlLocator>,
}

struct CaptureFailureNote {
    reason: &'static str,
    code: Option<String>,
    message: String,
}

pub(super) fn handle(
    service: &impl McpService,
    model: &ModelSessionInfo,
    arguments: Value,
) -> Result<Value> {
    let args: PressArgs = match serde_json::from_value(arguments) {
        Ok(value) => value,
        Err(_) => return invalid_request_tool_error("Invalid checked press"),
    };

    let has_single = args.element_index.is_some() || args.effect.is_some();
    let has_steps = args.steps.is_some();
    if has_single == has_steps {
        return invalid_request_tool_error(
            "Invalid checked press: pass either element_index + effect or steps, not both.",
        );
    }

    if let (Some(element_index), Some(effect)) = (args.element_index, args.effect) {
        if args.reversible.is_some() {
            return invalid_request_tool_error(
                "Invalid checked press: reversible is only valid with steps.",
            );
        }
        if args.background_only {
            return tool_error(
                "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
                "Checked presses require foreground input.",
            );
        }
        if let Err(reason) = effect.validate() {
            return invalid_request_tool_error(reason);
        }
        let Some(session_id) = service.mac_session() else {
            return tool_error(
                "ActionUnsupportedForEnvironment",
                "Checked presses require macOS",
            );
        };
        let window_ref = WindowShotRef {
            pid: args.pid,
            window_id: args.window_id,
            appshot_id: args.appshot_id,
            snapshot_id: args.snapshot_id,
        };
        return handle_single_press(
            service,
            model,
            &session_id,
            window_ref,
            PressStepInput {
                element_index,
                effect,
            },
            args.include_observation,
        );
    }

    let Some(steps) = args.steps else {
        return invalid_request_tool_error("Invalid checked press");
    };
    if steps.is_empty() || steps.len() > MAX_PRESS_STEPS {
        return invalid_request_tool_error("Checked press steps must contain 1 to 4 entries.");
    }
    if args.background_only {
        return tool_error(
            "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
            "Checked presses require foreground input.",
        );
    }
    if steps.len() >= 2 && args.reversible != Some(true) {
        return invalid_request_tool_error(
            "Two or more press steps require reversible: true to confirm every step is reversible and needs no further approval.",
        );
    }
    for step in &steps {
        if let Err(reason) = step.effect.validate() {
            return invalid_request_tool_error(reason);
        }
    }
    let Some(session_id) = service.mac_session() else {
        return tool_error(
            "ActionUnsupportedForEnvironment",
            "Checked presses require macOS",
        );
    };

    let window_ref = WindowShotRef {
        pid: args.pid,
        window_id: args.window_id,
        appshot_id: args.appshot_id,
        snapshot_id: args.snapshot_id,
    };
    handle_steps_press(
        service,
        model,
        &session_id,
        window_ref,
        steps,
        StepsOptions {
            reversible: args.reversible == Some(true),
            include_observation: args.include_observation,
        },
    )
}

fn execute_single_checked_press(
    service: &impl McpService,
    session_id: &str,
    window_ref: &WindowShotRef,
    element_index: usize,
    effect: MacEffect,
    deadline_ms: u32,
) -> Result<PressAttempt> {
    let context = CuaRequestContext {
        session_id: session_id.to_string(),
        turn_id: uuid::Uuid::new_v4().to_string(),
        appshot_id: Some(window_ref.appshot_id.clone()),
        deadline_ms: Some(deadline_ms),
    };
    match service.call(&ServiceRequest::MacAction {
        background_only: false,
        context: context.clone(),
        window: MacWindowTarget {
            pid: window_ref.pid,
            window_id: window_ref.window_id.clone(),
        },
        snapshot_id: window_ref.snapshot_id.clone(),
        operation: MacOperation::Press { element_index },
        effect: Some(effect),
        post_action_sleep_ms: 0,
    })? {
        ServiceResponse::MacAction {
            session_id,
            turn_id,
            snapshot_id,
            outcome,
            effect: Some(receipt),
        } if session_id == context.session_id
            && turn_id == context.turn_id
            && snapshot_id == window_ref.snapshot_id
            && receipt.consistent_with(&outcome) =>
        {
            if receipt.outcome == MacEffectOutcome::Verified {
                Ok(PressAttempt::Verified { outcome, receipt })
            } else {
                Ok(PressAttempt::Unknown {
                    code: outcome.code.clone(),
                    message: outcome.message.clone(),
                    outcome: Some(outcome),
                    receipt: Some(receipt),
                })
            }
        }
        ServiceResponse::Error { code, message, .. } => {
            if is_uncertain_outcome_code(&code) {
                Ok(PressAttempt::Unknown {
                    code,
                    message,
                    outcome: None,
                    receipt: None,
                })
            } else {
                Ok(PressAttempt::Refused { code, message })
            }
        }
        _ => Ok(PressAttempt::Unknown {
            code: "SKY_CUA_ACTION_OUTCOME_UNKNOWN".to_string(),
            message: "Missing effect receipt. Observe again before continuing.".to_string(),
            outcome: None,
            receipt: None,
        }),
    }
}

fn handle_single_press(
    service: &impl McpService,
    model: &ModelSessionInfo,
    session_id: &str,
    window_ref: WindowShotRef,
    step: PressStepInput,
    include_observation: bool,
) -> Result<Value> {
    let target = window_ref.to_post_action_target();
    match execute_single_checked_press(
        service,
        session_id,
        &window_ref,
        step.element_index,
        step.effect,
        SINGLE_PRESS_DEADLINE_MS,
    )? {
        PressAttempt::Verified { outcome, receipt } => {
            let result = json!({
                "content":[{"type":"text","text":action_summary(&outcome)}],
                "structuredContent":{"outcome":outcome,"effect":receipt},"isError":!outcome.success
            });
            Ok(attach_post_action_observation(
                service,
                model,
                include_observation,
                PostActionWaitPolicy::SingleCapture,
                target,
                result,
            ))
        }
        PressAttempt::Unknown {
            outcome: Some(outcome),
            receipt: Some(receipt),
            ..
        } => {
            let should_observe = outcome.success || is_uncertain_outcome_code(&outcome.code);
            let result = json!({
                "content":[{"type":"text","text":action_summary(&outcome)}],
                "structuredContent":{"outcome":outcome,"effect":receipt},"isError":!outcome.success
            });
            if should_observe {
                Ok(attach_post_action_observation(
                    service,
                    model,
                    include_observation,
                    PostActionWaitPolicy::SingleCapture,
                    target,
                    result,
                ))
            } else {
                Ok(result)
            }
        }
        PressAttempt::Unknown { code, message, .. } => {
            let result = tool_error(code, message)?;
            Ok(attach_post_action_observation(
                service,
                model,
                include_observation,
                PostActionWaitPolicy::SingleCapture,
                target,
                result,
            ))
        }
        PressAttempt::Refused { code, message } => tool_error(code, message),
    }
}

fn effect_element_index(effect: &MacEffect) -> Option<usize> {
    match effect {
        MacEffect::WindowTitle { .. } => None,
        MacEffect::Value { element_index, .. } | MacEffect::Selected { element_index, .. } => {
            Some(*element_index)
        }
    }
}

fn rewrite_effect_index(effect: &MacEffect, new_index: usize) -> MacEffect {
    match effect {
        MacEffect::WindowTitle { expected } => MacEffect::WindowTitle {
            expected: expected.clone(),
        },
        MacEffect::Value { expected, .. } => MacEffect::Value {
            element_index: new_index,
            expected: expected.clone(),
        },
        MacEffect::Selected { expected, .. } => MacEffect::Selected {
            element_index: new_index,
            expected: *expected,
        },
    }
}

fn prepare_step_locators(
    original: &RecordedDesktopObservation,
    steps: &[PressStepInput],
    reports: &mut [StepReport],
) -> Result<Vec<StepLocators>, &'static str> {
    let mut locators = Vec::with_capacity(steps.len().saturating_sub(1));
    for (idx, step) in steps.iter().enumerate().skip(1) {
        let control = match original.unique_locator_for_index(step.element_index) {
            Ok(locator) => locator,
            Err(failure) => {
                reports[idx].status = StepStatus::Refused;
                reports[idx].message = Some(failure.describe(&format!(
                    "Step {} control (index {})",
                    idx + 1,
                    step.element_index
                )));
                return Err(failure.stop_reason());
            }
        };
        let effect_target = if let Some(effect_idx) = effect_element_index(&step.effect) {
            match original.unique_locator_for_index(effect_idx) {
                Ok(locator) => Some(locator),
                Err(failure) => {
                    reports[idx].status = StepStatus::Refused;
                    reports[idx].message = Some(failure.describe(&format!(
                        "Step {} effect control (index {effect_idx})",
                        idx + 1
                    )));
                    return Err(failure.stop_reason());
                }
            }
        } else {
            None
        };
        locators.push(StepLocators {
            control,
            effect_target,
        });
    }
    Ok(locators)
}

fn build_eligible_sequence_plan(
    service: &impl McpService,
    session_id: &str,
    window_ref: &WindowShotRef,
    original: &RecordedDesktopObservation,
    steps: &[PressStepInput],
    reversible: bool,
) -> Option<(CuaRequestContext, MacSequence)> {
    if !reversible || !(2..=MAX_PRESS_STEPS).contains(&steps.len()) {
        return None;
    }
    let titles: Vec<&str> = steps
        .iter()
        .map(|step| match &step.effect {
            MacEffect::WindowTitle { expected } => Some(expected.as_str()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if titles.windows(2).any(|pair| pair[0] == pair[1]) {
        return None;
    }
    let step_indices: Vec<usize> = steps.iter().map(|step| step.element_index).collect();
    let eligibility = SequenceEligibilityRequest {
        session_id,
        pid: window_ref.pid,
        window_id: &window_ref.window_id,
        appshot_id: &window_ref.appshot_id,
        snapshot_id: &window_ref.snapshot_id,
        step_indices: &step_indices,
        first_expected_title: titles[0],
    };
    let reversible_presses = original.sequence_reversible_presses(&eligibility)?;

    let plan_steps: Vec<MacSequenceStep> = steps
        .iter()
        .enumerate()
        .map(|(idx, step)| MacSequenceStep {
            id: (idx + 1) as u16,
            element_index: step.element_index,
            effect: step.effect.clone(),
        })
        .collect();
    let plan = MacSequence {
        window: MacWindowTarget {
            pid: window_ref.pid,
            window_id: window_ref.window_id.clone(),
        },
        snapshot_id: window_ref.snapshot_id.clone(),
        deadline_unix_ms: service
            .unix_now_ms()
            .saturating_add(u64::from(SEQUENCE_DEADLINE_MS)),
        background_only: false,
        reversible_presses,
        steps: plan_steps,
    };
    plan.validate().ok()?;

    let context = CuaRequestContext {
        session_id: session_id.to_string(),
        turn_id: uuid::Uuid::new_v4().to_string(),
        appshot_id: Some(window_ref.appshot_id.clone()),
        deadline_ms: Some(SEQUENCE_DEADLINE_MS),
    };
    Some((context, plan))
}

fn sequence_receipt_is_consistent(
    expected: &ExpectedSequenceReply<'_>,
    actual: &ActualSequenceReply<'_>,
) -> bool {
    if actual.session_id != expected.session_id
        || actual.turn_id != expected.turn_id
        || actual.snapshot_id != expected.snapshot_id
    {
        return false;
    }
    let receipt = actual.receipt;
    let total = expected.step_ids.len();
    let verified_len = receipt.verified.len();
    if verified_len > total {
        return false;
    }
    let mut prev_revision = 0u64;
    for (idx, evidence) in receipt.verified.iter().enumerate() {
        if evidence.id != expected.step_ids[idx] {
            return false;
        }
        let effect = &evidence.effect;
        if effect.outcome != MacEffectOutcome::Verified
            || !effect.possible_write
            || effect.reads == 0
            || effect.fallback_reads > effect.reads
            || effect.revision <= prev_revision
        {
            return false;
        }
        prev_revision = effect.revision;
    }
    let expected_revision = (verified_len > 0).then_some(prev_revision);
    if receipt.revision != expected_revision {
        return false;
    }
    match receipt.stop {
        MacSequenceStop::Complete => {
            verified_len == total
                && receipt.skipped.is_empty()
                && receipt.last_possible_write == expected.step_ids.last().copied()
        }
        MacSequenceStop::Unknown => {
            verified_len < total
                && receipt.last_possible_write == Some(expected.step_ids[verified_len])
                && receipt.skipped == expected.step_ids[verified_len + 1..]
        }
        MacSequenceStop::Refused | MacSequenceStop::Cancelled | MacSequenceStop::Deadline => {
            let expected_last_write = verified_len
                .checked_sub(1)
                .map(|idx| expected.step_ids[idx]);
            verified_len < total
                && receipt.last_possible_write == expected_last_write
                && receipt.skipped == expected.step_ids[verified_len..]
        }
    }
}

fn mark_all_unknown(reports: &mut [StepReport], code: &str, message: &str) {
    for report in reports.iter_mut() {
        report.status = StepStatus::Unknown;
        report.code = Some(code.to_string());
        report.message = Some(message.to_string());
    }
}

fn finish_sequence_outcome(
    service: &impl McpService,
    model: &ModelSessionInfo,
    target: Option<PostActionTarget>,
    reports: &mut [StepReport],
    expected: &ExpectedSequenceReply<'_>,
    response: Result<ServiceResponse>,
) -> Value {
    let mut need_final_capture = false;
    let stop_reason = match response {
        Ok(ServiceResponse::MacSequence {
            session_id,
            turn_id,
            snapshot_id,
            receipt,
        }) => {
            let actual = ActualSequenceReply {
                session_id: &session_id,
                turn_id: &turn_id,
                snapshot_id: &snapshot_id,
                receipt: &receipt,
            };
            if !sequence_receipt_is_consistent(expected, &actual) {
                mark_all_unknown(
                    reports,
                    "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                    "Sequence receipt was inconsistent; observe again before continuing.",
                );
                need_final_capture = true;
                "inconsistent_receipt"
            } else {
                let verified_len = receipt.verified.len();
                for (idx, evidence) in receipt.verified.into_iter().enumerate() {
                    reports[idx].status = StepStatus::Verified;
                    reports[idx].effect = Some(evidence.effect);
                }
                match receipt.stop {
                    MacSequenceStop::Complete => {
                        need_final_capture = true;
                        "all_verified"
                    }
                    MacSequenceStop::Unknown => {
                        reports[verified_len].status = StepStatus::Unknown;
                        reports[verified_len].code =
                            Some("SKY_CUA_ACTION_OUTCOME_UNKNOWN".to_string());
                        reports[verified_len].message = Some(
                            "Sequence step outcome is unknown; observe again before continuing."
                                .to_string(),
                        );
                        need_final_capture = true;
                        "step_unknown"
                    }
                    MacSequenceStop::Refused => {
                        reports[verified_len].status = StepStatus::Refused;
                        reports[verified_len].message = Some(
                            "Sequence refused before pressing this control; observe again before continuing."
                                .to_string(),
                        );
                        need_final_capture = receipt.last_possible_write.is_some();
                        "sequence_refused"
                    }
                    MacSequenceStop::Cancelled => {
                        need_final_capture = receipt.last_possible_write.is_some();
                        "cancelled"
                    }
                    MacSequenceStop::Deadline => {
                        need_final_capture = receipt.last_possible_write.is_some();
                        "time_limit"
                    }
                }
            }
        }
        Ok(ServiceResponse::Error { code, message, .. }) => {
            if is_uncertain_outcome_code(&code) {
                mark_all_unknown(reports, &code, &message);
                need_final_capture = true;
                "step_unknown"
            } else if code == "Cancelled" || code == "SKY_CUA_TURN_CANCELLED" {
                "cancelled"
            } else {
                reports[0].status = StepStatus::Refused;
                reports[0].code = Some(code);
                reports[0].message = Some(message);
                "sequence_refused"
            }
        }
        Ok(_) => {
            mark_all_unknown(
                reports,
                "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                "Unexpected sequence reply; observe again before continuing.",
            );
            need_final_capture = true;
            "step_unknown"
        }
        Err(error) => {
            mark_all_unknown(
                reports,
                "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                &error.to_string(),
            );
            need_final_capture = true;
            "step_unknown"
        }
    };

    let result = build_steps_reply(StepsRoute::Sequence, reports, stop_reason);
    if need_final_capture
        && !service.is_cancelled()
        && let Some(target) = target
    {
        attach_post_action_observation(
            service,
            model,
            true,
            PostActionWaitPolicy::SingleCapture,
            target,
            result,
        )
    } else {
        result
    }
}

fn handle_steps_press(
    service: &impl McpService,
    model: &ModelSessionInfo,
    session_id: &str,
    window_ref: WindowShotRef,
    steps: Vec<PressStepInput>,
    options: StepsOptions,
) -> Result<Value> {
    let StepsOptions {
        reversible,
        include_observation,
    } = options;
    let call_start_ms = service.now_ms();
    let original_obs = service
        .desktop_observations()
        .and_then(|cache| cache.lookup(&window_ref.appshot_id, Some(&window_ref.snapshot_id)));

    let mut reports: Vec<StepReport> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| StepReport::not_started(i + 1, step.element_index))
        .collect();

    // Refuse before input if step 1 targets hidden/suppressed text.
    if let Some(orig) = &original_obs {
        let step0_hidden = orig.control_has_hidden_text(steps[0].element_index)
            || effect_element_index(&steps[0].effect)
                .is_some_and(|idx| orig.control_has_hidden_text(idx));
        if step0_hidden {
            reports[0].status = StepStatus::Refused;
            reports[0].message =
                Some("Step 1 references a control with hidden or password-protected text.".into());
            return Ok(build_steps_reply(
                StepsRoute::CheckedPresses,
                &reports,
                "control_hidden_text",
            ));
        }
    }

    // Choose the sequence route up front when eligible. The only fallback to
    // separate checked presses is when capability negotiation reports the
    // sequence capability absent before any input is dispatched.
    if let Some(orig) = &original_obs
        && let Some((context, plan)) =
            build_eligible_sequence_plan(service, session_id, &window_ref, orig, &steps, reversible)
    {
        if service.is_cancelled() {
            return Ok(build_steps_reply(
                StepsRoute::Sequence,
                &reports,
                "cancelled",
            ));
        }
        let step_ids: Vec<u16> = plan.steps.iter().map(|step| step.id).collect();
        let request = ServiceRequest::MacSequence {
            context,
            plan: Box::new(plan),
        };
        let response = service.call(&request);
        let capability_missing = matches!(
            &response,
            Ok(ServiceResponse::Error { code, .. }) if code == "SKY_CUA_CAPABILITY_MISSING"
        );
        if !capability_missing {
            let ServiceRequest::MacSequence { context, plan } = &request else {
                unreachable!();
            };
            let expected = ExpectedSequenceReply {
                session_id: &context.session_id,
                turn_id: &context.turn_id,
                snapshot_id: &plan.snapshot_id,
                step_ids: &step_ids,
            };
            let target = include_observation.then(|| window_ref.to_post_action_target());
            return Ok(finish_sequence_outcome(
                service,
                model,
                target,
                &mut reports,
                &expected,
                response,
            ));
        }
    }

    // For 2+ steps, every subsequent step's control (and effect target) must be
    // uniquely identifiable in the original cached observation before any input.
    let step_locators = if steps.len() >= 2 {
        let Some(orig) = original_obs.as_ref().filter(|obs| {
            obs.window_id == window_ref.window_id && obs.pid.is_none_or(|pid| pid == window_ref.pid)
        }) else {
            reports[1].status = StepStatus::Refused;
            reports[1].message = Some(
                "Original observation for this window is not cached; observe(surface=\"desktop\") before running multiple press steps."
                    .into(),
            );
            return Ok(build_steps_reply(
                StepsRoute::CheckedPresses,
                &reports,
                "no_baseline",
            ));
        };
        match prepare_step_locators(orig, &steps, &mut reports) {
            Ok(locators) => locators,
            Err(stop_reason) => {
                return Ok(build_steps_reply(
                    StepsRoute::CheckedPresses,
                    &reports,
                    stop_reason,
                ));
            }
        }
    } else {
        Vec::new()
    };

    let capture_spec = CaptureWindowSpec {
        session_id,
        expected_pid: Some(window_ref.pid),
        window_id: &window_ref.window_id,
        require_session_scoped: true,
        background_only: false,
    };

    let mut stop_reason = "all_verified";
    let mut need_final_capture = false;
    let mut reusable_capture: Option<Box<CapturedWindow>> = None;
    let mut terminal_capture_failure: Option<CaptureFailureNote> = None;

    for (idx, step) in steps.iter().enumerate() {
        if service.is_cancelled() {
            stop_reason = "cancelled";
            break;
        }
        let elapsed_ms = service.now_ms().saturating_sub(call_start_ms);
        let remaining_ms = STEPS_TOTAL_BUDGET_MS.saturating_sub(elapsed_ms);
        if remaining_ms < u64::from(SINGLE_PRESS_DEADLINE_MS) {
            stop_reason = "time_limit";
            break;
        }

        let (active_ref, press_index, press_effect) = if idx == 0 {
            (
                WindowShotRef {
                    pid: window_ref.pid,
                    window_id: window_ref.window_id.clone(),
                    appshot_id: window_ref.appshot_id.clone(),
                    snapshot_id: window_ref.snapshot_id.clone(),
                },
                step.element_index,
                step.effect.clone(),
            )
        } else {
            if remaining_ms <= u64::from(SINGLE_PRESS_DEADLINE_MS) {
                stop_reason = "time_limit";
                break;
            }
            let cap_deadline_ms = remaining_ms.min(MAX_STEP_CAPTURE_DEADLINE_MS) as u32;
            let captured = match capture_exact_window(service, &capture_spec, cap_deadline_ms) {
                SingleCaptureOutcome::Captured(captured) => captured,
                SingleCaptureOutcome::Cancelled => {
                    stop_reason = "cancelled";
                    break;
                }
                SingleCaptureOutcome::Unavailable {
                    reason,
                    code,
                    message,
                    ..
                } => {
                    stop_reason = reason;
                    terminal_capture_failure = Some(CaptureFailureNote {
                        reason,
                        code,
                        message,
                    });
                    break;
                }
            };
            // This capture reflects state right after the prior verified step.
            need_final_capture = false;
            reusable_capture = Some(captured);

            if service.is_cancelled() {
                stop_reason = "cancelled";
                break;
            }
            let elapsed_after_cap = service.now_ms().saturating_sub(call_start_ms);
            let remaining_after_cap = STEPS_TOTAL_BUDGET_MS.saturating_sub(elapsed_after_cap);
            if remaining_after_cap < u64::from(SINGLE_PRESS_DEADLINE_MS) {
                stop_reason = "time_limit";
                break;
            }

            let locator = &step_locators[idx - 1];
            let fresh_obs = &reusable_capture.as_ref().expect("just captured").after;
            let matched_index = match fresh_obs.resolve_unique_control(&locator.control, true) {
                Ok(new_index) => new_index,
                Err(failure) => {
                    reports[idx].status = StepStatus::Refused;
                    reports[idx].message = Some(failure.describe(&format!(
                        "Step {} control (original index {})",
                        idx + 1,
                        step.element_index
                    )));
                    stop_reason = failure.stop_reason();
                    break;
                }
            };
            let matched_effect = if let Some(effect_locator) = &locator.effect_target {
                match fresh_obs.resolve_unique_control(effect_locator, false) {
                    Ok(new_effect_index) => rewrite_effect_index(&step.effect, new_effect_index),
                    Err(failure) => {
                        reports[idx].status = StepStatus::Refused;
                        reports[idx].message =
                            Some(failure.describe(&format!("Step {} effect control", idx + 1)));
                        stop_reason = failure.stop_reason();
                        break;
                    }
                }
            } else {
                step.effect.clone()
            };
            let active_ref = WindowShotRef {
                pid: window_ref.pid,
                window_id: window_ref.window_id.clone(),
                appshot_id: fresh_obs.appshot_id.clone(),
                snapshot_id: fresh_obs.snapshot_id.clone(),
            };
            (active_ref, matched_index, matched_effect)
        };

        let attempt = match execute_single_checked_press(
            service,
            session_id,
            &active_ref,
            press_index,
            press_effect,
            SINGLE_PRESS_DEADLINE_MS,
        ) {
            Ok(attempt) => attempt,
            Err(error) => PressAttempt::Unknown {
                code: "SKY_CUA_ACTION_OUTCOME_UNKNOWN".to_string(),
                message: error.to_string(),
                outcome: None,
                receipt: None,
            },
        };
        match attempt {
            PressAttempt::Verified { outcome, receipt } => {
                reports[idx].status = StepStatus::Verified;
                reports[idx].message = Some(outcome.message);
                reports[idx].effect = Some(receipt);
                reusable_capture = None;
                need_final_capture = true;
            }
            PressAttempt::Unknown {
                code,
                message,
                receipt,
                ..
            } => {
                reports[idx].status = StepStatus::Unknown;
                reports[idx].code = Some(code);
                reports[idx].message = Some(message);
                reports[idx].effect = receipt;
                stop_reason = "step_unknown";
                reusable_capture = None;
                need_final_capture = true;
                break;
            }
            PressAttempt::Refused { code, message } => {
                reports[idx].status = StepStatus::Refused;
                reports[idx].code = Some(code);
                reports[idx].message = Some(message);
                stop_reason = "step_refused";
                break;
            }
        }
    }

    let mut result = build_steps_reply(StepsRoute::CheckedPresses, &reports, stop_reason);
    if include_observation && !service.is_cancelled() {
        if let Some(failure) = terminal_capture_failure {
            attach_unavailable_observation(
                &mut result,
                failure.reason,
                failure.code.as_deref(),
                &failure.message,
            );
        } else if need_final_capture {
            let original_target = window_ref.to_post_action_target();
            result = attach_post_action_observation(
                service,
                model,
                true,
                PostActionWaitPolicy::SingleCapture,
                original_target,
                result,
            );
        } else if let Some(captured) = reusable_capture {
            attach_captured_observation(&mut result, model, original_obs.as_ref(), &captured, 0, 1);
        }
    }

    Ok(result)
}

fn build_steps_reply(route: StepsRoute, reports: &[StepReport], stop_reason: &str) -> Value {
    let total_steps = reports.len();
    let verified_count = reports
        .iter()
        .filter(|report| report.status == StepStatus::Verified)
        .count();
    let all_verified = verified_count == total_steps;

    let mut text = String::new();
    let _ = write!(
        text,
        "Verified {verified_count} of {total_steps} press step(s) via {} (stop_reason={stop_reason}).",
        route.as_str()
    );
    for report in reports {
        let _ = write!(
            text,
            "\n- Step {} [index {}]: {}",
            report.step,
            report.element_index,
            report.status.as_str()
        );
        if let Some(code) = &report.code {
            let _ = write!(text, " ({code})");
        }
        if let Some(message) = &report.message
            && !message.trim().is_empty()
        {
            let _ = write!(text, " - {}", message.trim());
        }
    }
    if !all_verified && verified_count > 0 {
        text.push_str("\nDo not repeat the verified step(s).");
    }

    let steps_json: Vec<Value> = reports.iter().map(StepReport::to_json).collect();
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": {
            "route": route.as_str(),
            "all_verified": all_verified,
            "verified_count": verified_count,
            "total_steps": total_steps,
            "stop_reason": stop_reason,
            "steps": steps_json
        },
        "isError": !all_verified
    })
}
