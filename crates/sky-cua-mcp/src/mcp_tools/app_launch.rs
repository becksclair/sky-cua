//! macOS `desktop_launch_app`: open one installed app by bundle identifier.
//!
//! Reached only when this process advertises the macOS contract, which needs
//! the machine-level opt-in. The client rechecks its own policy and the
//! service rechecks its policy on every request, so a stale session cannot
//! keep launching after an opt-out on either side.

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use sky_cua_platform::model::{ServiceRequest, ServiceResponse, validate_bundle_identifier};

use super::{McpService, tool_error};

pub(super) fn handle_macos_launch(service: &impl McpService, arguments: &Value) -> Result<Value> {
    // The input schema has already refused command, args and unknown fields.
    let Some(bundle_id) = arguments.get("bundle_id").and_then(Value::as_str) else {
        return tool_error("InvalidRequest", "desktop_launch_app requires 'bundle_id'");
    };
    if let Err(message) = validate_bundle_identifier(bundle_id) {
        return tool_error("InvalidRequest", message);
    }
    // This process's own config or veto may have changed since tools/list.
    if let Err(message) =
        sky_cua_platform::config::resolved_macos_app_launch_with_env(&service.env())
    {
        return tool_error("MacosAppLaunchDisabled", message);
    }
    match service.call(&ServiceRequest::LaunchInstalledApplication {
        bundle_id: bundle_id.to_string(),
    })? {
        ServiceResponse::LaunchApplication {
            pid,
            destination_appshot,
            diagnostics,
            reused_running_instance,
            frontmost,
        } => {
            if let Some(appshot) = destination_appshot.as_deref()
                && let Some(cache) = service.desktop_observations()
            {
                cache.record_appshot(appshot, Some(pid));
            }
            let verb = if reused_running_instance {
                "Reused the running instance of"
            } else {
                "Launched"
            };
            let destination = if destination_appshot.is_some() {
                "with its destination window AppShot"
            } else {
                "without a destination AppShot (see diagnostics)"
            };
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("{verb} {bundle_id} (pid {pid}) {destination}.")
                }],
                "structuredContent": {
                    "bundle_id": bundle_id,
                    "pid": pid,
                    "reused_running_instance": reused_running_instance,
                    "frontmost": frontmost,
                    "destination_appshot": destination_appshot,
                    "diagnostics": diagnostics,
                },
                "isError": false
            }))
        }
        ServiceResponse::Error { code, message, .. } => tool_error(code, message),
        other => Err(anyhow!(
            "unexpected response for desktop_launch_app: {other:?}"
        )),
    }
}
