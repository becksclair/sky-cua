//! Browser control for the Computer Use daemon.
//!
//! [`BrowserControlRuntime`] schedules browser operations and owns tab leases.
//! [`codex_browser_compat`] adapts Codex Desktop's upstream protocol to it.
//! Both need Unix sockets, so other platforms get a stand-in that reports
//! browser control as unsupported.

#[cfg(unix)]
mod activity;
#[cfg(unix)]
pub mod codex_browser_compat;
#[cfg(unix)]
mod control_plane;
#[cfg(unix)]
mod model_image;
#[cfg(all(test, unix))]
mod protocol;
#[cfg(unix)]
mod status;
#[cfg(not(unix))]
mod unsupported;

#[cfg(unix)]
pub use activity::{browser_session_lingering, mark_bridge_activity};
#[cfg(unix)]
pub use control_plane::BrowserControlRuntime;
pub use sky_cua_platform::config::BrowserControlMode;
#[cfg(unix)]
use sky_cua_platform::model::DiagnosticEntry;
#[cfg(unix)]
pub use status::browser_status_deadline_exceeded;
#[cfg(not(unix))]
pub use unsupported::{
    BrowserControlRuntime, browser_control_mode, browser_session_lingering,
    browser_status_deadline_exceeded, mark_bridge_activity,
};

#[cfg(unix)]
pub fn browser_control_mode(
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
