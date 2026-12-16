//! Uses the same session-scoped Mac AppShot and cancellable transport as drag_between.
use super::*;
use sky_cua_platform::model::{
    CuaRequestContext, MacEffect, MacEffectOutcome, MacOperation, MacWindowTarget,
};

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
}

pub(super) fn handle(service: &impl McpService, arguments: Value) -> Result<Value> {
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
            && receipt.fallback_reads <= receipt.reads
            && receipt.possible_write
            && matches!(
                receipt.outcome,
                MacEffectOutcome::Unknown | MacEffectOutcome::Verified
            )
            && outcome.success == (receipt.outcome == MacEffectOutcome::Verified)
            && (!outcome.success || (receipt.revision > 0 && receipt.reads > 0)) =>
        {
            Ok(json!({
                "content":[{"type":"text","text":action_summary(&outcome)}],
                "structuredContent":{"outcome":outcome,"effect":receipt},"isError":!outcome.success
            }))
        }
        ServiceResponse::Error { code, message, .. } => tool_error(code, message),
        _ => tool_error(
            "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
            "Missing effect receipt. Observe again before continuing.",
        ),
    }
}
