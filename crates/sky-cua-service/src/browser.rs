mod activity;
mod control_plane;
mod model_image;
#[cfg(test)]
mod protocol;
mod status;

pub(crate) use activity::{browser_session_lingering, mark_bridge_activity};
pub(crate) use control_plane::BrowserControlRuntime;
pub(crate) use sky_cua_platform::config::BrowserControlMode;
use sky_cua_platform::model::DiagnosticEntry;
pub(crate) use status::browser_status_deadline_exceeded;

pub(crate) fn browser_control_mode(
    env: &sky_cua_platform::Env,
) -> Result<BrowserControlMode, DiagnosticEntry> {
    sky_cua_platform::config::resolved_browser_control_config_with_env(env)
        .map(|_| BrowserControlMode::Browse)
        .map_err(|message| DiagnosticEntry {
            code: "BrowserControlModeInvalid".into(),
            message,
            details: None,
        })
}
