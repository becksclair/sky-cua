mod activity;
mod control_plane;
mod model_image;
#[cfg(test)]
mod protocol;
mod status;

pub(crate) use activity::{browser_session_lingering, mark_bridge_activity};
pub(crate) use control_plane::BrowserControlRuntime;
use sky_cua_platform::BROWSER_ENV_HEALTH_KEYS;
pub(crate) use sky_cua_platform::config::BrowserControlMode;
use sky_cua_platform::model::DiagnosticEntry;
pub(crate) use status::browser_status_deadline_exceeded;
use std::collections::BTreeMap;

pub(crate) fn browser_control_mode() -> Result<BrowserControlMode, DiagnosticEntry> {
    sky_cua_platform::config::resolved_browser_control_config()
        .map(|_| BrowserControlMode::Browse)
        .map_err(|message| DiagnosticEntry {
            code: "BrowserControlModeInvalid".into(),
            message,
            details: None,
        })
}

pub(crate) fn browser_env_values_present() -> BTreeMap<String, String> {
    BROWSER_ENV_HEALTH_KEYS
        .iter()
        .filter_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.is_empty())
                .map(|value| ((*key).to_string(), value))
        })
        .collect()
}
