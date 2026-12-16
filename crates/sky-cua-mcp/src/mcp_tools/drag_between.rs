use super::post_action::{
    PostActionTarget, PostActionWaitPolicy, attach_post_action_observation,
    default_include_observation, is_uncertain_outcome_code,
};
use super::*;
use sky_cua_platform::model::{
    CuaRequestContext, MacDragDestination, MacOperation, MacWindowTarget,
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Drag {
    pid: u32,
    window_id: String,
    appshot_id: String,
    snapshot_id: String,
    from_x: f64,
    from_y: f64,
    destination: MacDragDestination,
    to_x: f64,
    to_y: f64,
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
    let drag: Drag = serde_json::from_value(arguments)?;
    if drag.background_only {
        return tool_error(
            "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
            "Cross-window drag requires foreground pointer input.",
        );
    }
    let Some(session_id) = service.mac_session() else {
        return tool_error(
            "ActionUnsupportedForEnvironment",
            "drag_between requires macOS",
        );
    };
    let cross_window_note =
        (drag.pid != drag.destination.pid || drag.window_id != drag.destination.window_id).then(
            || {
                format!(
                    "Cross-window drag observed destination window {} (pid {}); observe source window {} separately if needed.",
                    drag.destination.window_id, drag.destination.pid, drag.window_id
                )
            },
        );
    let target = PostActionTarget {
        appshot_id: drag.destination.appshot_id.clone(),
        snapshot_id: Some(drag.destination.snapshot_id.clone()),
        explicit_pid: Some(drag.destination.pid),
        explicit_window_id: Some(drag.destination.window_id.clone()),
        cross_window_note,
        background_only: false,
    };
    let context = CuaRequestContext {
        session_id,
        turn_id: uuid::Uuid::new_v4().to_string(),
        appshot_id: Some(drag.appshot_id),
        deadline_ms: None,
    };
    match service.call(&ServiceRequest::MacAction {
        background_only: false,
        context: context.clone(),
        window: MacWindowTarget {
            pid: drag.pid,
            window_id: drag.window_id,
        },
        snapshot_id: drag.snapshot_id.clone(),
        operation: MacOperation::DragBetween {
            from_x: drag.from_x,
            from_y: drag.from_y,
            destination: drag.destination,
            to_x: drag.to_x,
            to_y: drag.to_y,
        },
        post_action_sleep_ms: 0,
        effect: None,
    })? {
        ServiceResponse::MacAction {
            session_id,
            turn_id,
            snapshot_id,
            outcome,
            effect: None,
        } if session_id == context.session_id
            && turn_id == context.turn_id
            && snapshot_id == drag.snapshot_id =>
        {
            let should_observe = outcome.success || is_uncertain_outcome_code(&outcome.code);
            let result = json!({
                "content":[{"type":"text","text":action_summary(&outcome)}],
                "structuredContent":outcome,"isError":!outcome.success
            });
            if should_observe {
                let wait_policy = if outcome.success {
                    PostActionWaitPolicy::WaitForChange
                } else {
                    PostActionWaitPolicy::SingleCapture
                };
                Ok(attach_post_action_observation(
                    service,
                    model,
                    drag.include_observation,
                    wait_policy,
                    target,
                    result,
                ))
            } else {
                Ok(result)
            }
        }
        ServiceResponse::Error { code, message, .. } if is_uncertain_outcome_code(&code) => {
            let result = tool_error("SKY_CUA_ACTION_OUTCOME_UNKNOWN", message)?;
            Ok(attach_post_action_observation(
                service,
                model,
                drag.include_observation,
                PostActionWaitPolicy::SingleCapture,
                target,
                result,
            ))
        }
        ServiceResponse::Error { code, message, .. } => tool_error(code, message),
        _ => {
            let result = tool_error(
                "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                "Unexpected drag reply. Observe both windows before further input.",
            )?;
            Ok(attach_post_action_observation(
                service,
                model,
                drag.include_observation,
                PostActionWaitPolicy::SingleCapture,
                target,
                result,
            ))
        }
    }
}
