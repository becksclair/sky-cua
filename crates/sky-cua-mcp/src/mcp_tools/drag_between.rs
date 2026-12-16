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
}

pub(super) fn handle(service: &impl McpService, arguments: Value) -> Result<Value> {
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
            Ok(json!({
                "content":[{"type":"text","text":action_summary(&outcome)}],
                "structuredContent":outcome,"isError":!outcome.success
            }))
        }
        ServiceResponse::Error { code, message, .. } if code == "CuaActionOutcomeUnknown" => {
            tool_error("SKY_CUA_ACTION_OUTCOME_UNKNOWN", message)
        }
        ServiceResponse::Error { code, message, .. } => tool_error(code, message),
        _ => tool_error(
            "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
            "Unexpected drag reply. Observe both windows before further input.",
        ),
    }
}
