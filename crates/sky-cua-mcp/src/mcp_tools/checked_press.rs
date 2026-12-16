//! Uses the same session-scoped Mac AppShot and cancellable transport as drag_between.
use super::post_action::{
    PostActionTarget, PostActionWaitPolicy, attach_post_action_observation,
    default_include_observation, is_uncertain_outcome_code,
};
use super::*;
use sky_cua_platform::model::{CuaRequestContext, MacEffect, MacOperation, MacWindowTarget};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Press {
    pid: u32,
    window_id: String,
    appshot_id: String,
    snapshot_id: String,
    element_index: usize,
    effect: MacEffect,
    #[serde(default)]
    background_only: bool,
    #[serde(default = "default_include_observation")]
    include_observation: bool,
}

pub(super) fn handle(
    service: &impl McpService,
    model: &ModelSessionInfo,
    arguments: Value,
) -> Result<Value> {
    let press: Press = match serde_json::from_value(arguments) {
        Ok(value) => value,
        Err(_) => return invalid_request_tool_error("Invalid checked press"),
    };
    if press.background_only {
        return tool_error(
            "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
            "Checked presses require foreground input.",
        );
    }
    if let Err(reason) = press.effect.validate() {
        return invalid_request_tool_error(reason);
    }
    let Some(session_id) = service.mac_session() else {
        return tool_error(
            "ActionUnsupportedForEnvironment",
            "Checked presses require macOS",
        );
    };
    let target = PostActionTarget {
        appshot_id: press.appshot_id.clone(),
        snapshot_id: Some(press.snapshot_id.clone()),
        explicit_pid: Some(press.pid),
        explicit_window_id: Some(press.window_id.clone()),
        cross_window_note: None,
        background_only: false,
    };
    let context = CuaRequestContext {
        session_id,
        turn_id: uuid::Uuid::new_v4().to_string(),
        appshot_id: Some(press.appshot_id),
        deadline_ms: Some(1_500),
    };
    match service.call(&ServiceRequest::MacAction {
        background_only: false,
        context: context.clone(),
        window: MacWindowTarget {
            pid: press.pid,
            window_id: press.window_id,
        },
        snapshot_id: press.snapshot_id.clone(),
        operation: MacOperation::Press {
            element_index: press.element_index,
        },
        effect: Some(press.effect),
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
            && snapshot_id == press.snapshot_id
            && receipt.consistent_with(&outcome) =>
        {
            let should_observe = outcome.success || is_uncertain_outcome_code(&outcome.code);
            let result = json!({
                "content":[{"type":"text","text":action_summary(&outcome)}],
                "structuredContent":{"outcome":outcome,"effect":receipt},"isError":!outcome.success
            });
            if should_observe {
                Ok(attach_post_action_observation(
                    service,
                    model,
                    press.include_observation,
                    PostActionWaitPolicy::SingleCapture,
                    target,
                    result,
                ))
            } else {
                Ok(result)
            }
        }
        ServiceResponse::Error { code, message, .. } => {
            let is_uncertain = is_uncertain_outcome_code(&code);
            let result = tool_error(code, message)?;
            if is_uncertain {
                Ok(attach_post_action_observation(
                    service,
                    model,
                    press.include_observation,
                    PostActionWaitPolicy::SingleCapture,
                    target,
                    result,
                ))
            } else {
                Ok(result)
            }
        }
        _ => {
            let result = tool_error(
                "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                "Missing effect receipt. Observe again before continuing.",
            )?;
            Ok(attach_post_action_observation(
                service,
                model,
                press.include_observation,
                PostActionWaitPolicy::SingleCapture,
                target,
                result,
            ))
        }
    }
}
