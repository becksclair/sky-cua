pub mod app_instructions;
pub mod backend;
pub mod config;
pub mod diagnostics;
pub mod early_read;
pub mod effect_trace;
pub mod env;
pub mod fd_hygiene;
pub mod local_control;
pub mod log_rotation;
pub mod model;
pub mod overlay_spec_generated;
pub mod paths;
pub mod process;
pub mod request_scope;
#[cfg(unix)]
pub mod singleton_lock;
pub mod snapshot;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use overlay_spec_generated::overlay_spec;

#[cfg(test)]
mod overlay_spec_tests;

/// Environment keys repaired by the client launcher, forwarded to spawned
/// service processes, and reported in daemon desktop health. Includes `PATH`
/// because launch repair normalizes and forwards it alongside session vars.
pub const DESKTOP_LAUNCH_ENV_KEYS: &[&str] = &[
    "ACCESSIBILITY_ENABLED",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "NO_AT_BRIDGE",
    "PATH",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
];
/// Environment keys that describe the current graphical session, used for
/// client/daemon health comparison and Linux backend session hydration.
/// Intentionally excludes `PATH`: it is not a session identity variable and
/// is normalized separately by launch repair.
pub const GRAPHICAL_SESSION_ENV_KEYS: &[&str] = &[
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_CURRENT_DESKTOP",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
];
/// The daemon can report a stale selection without disclosing any profile values.
pub const BROWSE_RESTART_REQUIRED: &str = "browse_restart_required";
pub const BROWSER_ENV_HEALTH_KEYS: &[&str] = &[
    config::CODEX_BROWSER_SOCKET_PATH_ENV,
    config::MACHINE_CONFIG_PATH_ENV,
];
/// JSON-encoded `DoctorSessionEnvRepair` records forwarded by the MCP client
/// when it repairs a detached launch environment before spawning the daemon.
pub const CLIENT_SESSION_ENV_REPAIRS_ENV: &str = "SKY_CUA_CLIENT_SESSION_ENV_REPAIRS";
/// JSON-encoded graphical session keys intentionally removed by the MCP client
/// before spawning the daemon from a detached or remote launch environment.
pub const CLIENT_CLEARED_SESSION_ENV_KEYS_ENV: &str = "SKY_CUA_CLIENT_CLEARED_SESSION_ENV_KEYS";
/// Absolute path of the per-endpoint daemon log, set by the MCP client for the
/// service child it spawns so the long-lived daemon can size-cap and rotate its
/// own tracing output at runtime instead of appending unbounded until its next
/// launch. Set programmatically by `spawn_service`, never operator-tuned; when
/// absent (e.g. an operator running `sky-cua-service daemon` by hand) the daemon
/// falls back to plain stderr.
pub const DAEMON_LOG_PATH_ENV: &str = "SKY_CUA_DAEMON_LOG_PATH";

pub use app_instructions::{
    AppInstructionEntry, AppInstructionIndex, SetValueFallbackMode, SetValueRouting,
    app_instruction_entry_matches, app_instructions_index_path, app_instructions_root,
    focused_app_instruction_keys, normalize_app_instruction_key,
};
pub use backend::{
    AppDiscoveryBackend, CaptureBackend, DesktopBackend, FocusTracker, HeuristicsResolver,
    InputBackend, SemanticBackend,
};
pub use diagnostics::{BackendError, BackendErrorCode, DiagnosticBuilder};
pub use env::Env;
pub use model::*;
pub use paths::{
    OVERLAY_HOST_TCP_ADDR_ENV, SERVICE_SOCKET_PATH_ENV, SERVICE_TCP_ADDR_ENV, approvals_path,
    approvals_path_with_env, appshot_artifacts_dir, appshot_artifacts_dir_with_env,
    capture_artifacts_dir, capture_artifacts_dir_with_env, overlay_host_tcp_addr,
    overlay_host_tcp_addr_with_env, phone_direct_state_path, phone_direct_state_path_with_env,
    portal_tokens_path, portal_tokens_path_with_env, service_socket_path,
    service_socket_path_with_env, service_tcp_addr, service_tcp_addr_with_env, sky_cua_state_dir,
    sky_cua_state_dir_with_env,
};
pub use snapshot::new_snapshot_id;

/// Parse an X11 display string like `:0`, `:0.0`, `unix/:1`, `unix:2`
/// into its numeric part. Returns the number as a slice of the original
/// input, or `None` if the display is not a local `:`/`unix:` form.
pub fn x11_display_number(display: &str) -> Option<&str> {
    let value = display.trim();
    let value = value
        .strip_prefix("unix/:")
        .or_else(|| value.strip_prefix("unix:"))
        .or_else(|| value.strip_prefix(':'))?;
    let number = value.split('.').next()?;
    (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then_some(number)
}

#[cfg(test)]
mod env_key_tests {
    use super::{DESKTOP_LAUNCH_ENV_KEYS, GRAPHICAL_SESSION_ENV_KEYS, x11_display_number};

    #[test]
    fn graphical_session_keys_exclude_path() {
        assert!(!GRAPHICAL_SESSION_ENV_KEYS.contains(&"PATH"));
    }

    #[test]
    fn launch_keys_cover_graphical_session_and_spawn_only_keys() {
        for key in [
            "ACCESSIBILITY_ENABLED",
            "NO_AT_BRIDGE",
            "PATH",
            "XAUTHORITY",
        ] {
            assert!(DESKTOP_LAUNCH_ENV_KEYS.contains(&key));
        }
        for key in GRAPHICAL_SESSION_ENV_KEYS {
            assert!(
                DESKTOP_LAUNCH_ENV_KEYS.contains(key),
                "launch keys must cover session key {key}"
            );
        }
        assert_eq!(
            DESKTOP_LAUNCH_ENV_KEYS.len(),
            GRAPHICAL_SESSION_ENV_KEYS.len() + 4
        );
    }

    #[test]
    fn x11_display_number_parses_local_forms() {
        assert_eq!(x11_display_number(":0"), Some("0"));
        assert_eq!(x11_display_number(":0.0"), Some("0"));
        assert_eq!(x11_display_number("unix/:1"), Some("1"));
        assert_eq!(x11_display_number("unix:2"), Some("2"));
        assert_eq!(x11_display_number(" :10 "), Some("10"));
        assert_eq!(x11_display_number("localhost:10.0"), None);
        assert_eq!(x11_display_number(":a"), None);
        assert_eq!(x11_display_number(""), None);
    }
}
