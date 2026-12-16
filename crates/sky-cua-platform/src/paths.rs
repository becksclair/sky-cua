use std::io;
use std::path::PathBuf;

use crate::Env;

pub const SERVICE_SOCKET_PATH_ENV: &str = "SKY_CUA_SERVICE_SOCKET_PATH";
pub const SERVICE_TCP_ADDR_ENV: &str = "SKY_CUA_SERVICE_TCP_ADDR";
pub const OVERLAY_HOST_TCP_ADDR_ENV: &str = "SKY_CUA_OVERLAY_HOST_TCP_ADDR";
const APP_STATE_DIR_NAME: &str = "sky-cua";
const DEFAULT_WINDOWS_SERVICE_ADDR: &str = "127.0.0.1:48931";

#[must_use]
pub fn service_socket_path() -> PathBuf {
    service_socket_path_with_env(&Env::process())
}

#[must_use]
pub fn service_socket_path_with_env(env: &Env) -> PathBuf {
    if let Some(path) = env.var_os(SERVICE_SOCKET_PATH_ENV) {
        return PathBuf::from(path);
    }

    if let Some(runtime_dir) = env.var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        return runtime_dir.join("sky-cua").join("service.sock");
    }

    if let Some(cache_dir) = env.var_os("XDG_CACHE_HOME").map(PathBuf::from) {
        return cache_dir.join("sky-cua").join("service.sock");
    }

    if let Some(home) = env.var_os("HOME").map(PathBuf::from) {
        return home.join(".cache").join("sky-cua").join("service.sock");
    }

    std::env::temp_dir()
        .join(format!("sky-cua-uid-{}", current_uid()))
        .join("service.sock")
}

#[must_use]
pub fn service_tcp_addr() -> String {
    service_tcp_addr_with_env(&Env::process())
}

#[must_use]
pub fn service_tcp_addr_with_env(env: &Env) -> String {
    env.var(SERVICE_TCP_ADDR_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_WINDOWS_SERVICE_ADDR.to_string())
}

#[must_use]
pub fn overlay_host_tcp_addr() -> String {
    overlay_host_tcp_addr_with_env(&Env::process())
}

#[must_use]
pub fn overlay_host_tcp_addr_with_env(env: &Env) -> String {
    env.var(OVERLAY_HOST_TCP_ADDR_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default_overlay_host_tcp_addr(env))
}

fn default_overlay_host_tcp_addr(env: &Env) -> String {
    let service_addr = service_tcp_addr_with_env(env);
    if let Some((host, port)) = service_addr.rsplit_once(':')
        && let Ok(port) = port.parse::<u16>()
        && let Some(overlay_port) = port.checked_add(1)
    {
        return format!("{host}:{overlay_port}");
    }
    "127.0.0.1:48932".to_string()
}

pub fn sky_cua_state_dir() -> io::Result<PathBuf> {
    sky_cua_state_dir_with_env(&Env::process())
}

pub fn sky_cua_state_dir_with_env(env: &Env) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        let state_root = env.var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| env.var_os("APPDATA").map(PathBuf::from))
            .or_else(|| env.var_os("USERPROFILE").map(|home| PathBuf::from(home).join("AppData").join("Local")))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "cannot determine a per-user state directory because LOCALAPPDATA, APPDATA, and USERPROFILE are unset",
                )
            })?;
        Ok(state_root.join(APP_STATE_DIR_NAME))
    }

    #[cfg(not(windows))]
    {
        let state_root = env.var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env.var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "cannot determine a per-user state directory because neither XDG_STATE_HOME nor HOME is set",
            )
        })?;
        Ok(state_root.join(APP_STATE_DIR_NAME))
    }
}

/// Resolve the durable Companion Direct state file without depending on the
/// daemon's current working directory. Absolute overrides remain explicit;
/// relative overrides are names within the per-user state directory.
pub fn phone_direct_state_path(configured: Option<&str>) -> io::Result<PathBuf> {
    phone_direct_state_path_with_env(configured, &Env::process())
}

pub fn phone_direct_state_path_with_env(
    configured: Option<&str>,
    env: &Env,
) -> io::Result<PathBuf> {
    let configured = configured.map(str::trim).filter(|value| !value.is_empty());
    Ok(match configured {
        Some(path) => {
            let path = PathBuf::from(path);
            if path.is_absolute() {
                path
            } else {
                sky_cua_state_dir_with_env(env)?.join(path)
            }
        }
        None => sky_cua_state_dir_with_env(env)?.join("phone-direct-state.json"),
    })
}

pub fn portal_tokens_path() -> io::Result<PathBuf> {
    portal_tokens_path_with_env(&Env::process())
}

pub fn portal_tokens_path_with_env(env: &Env) -> io::Result<PathBuf> {
    Ok(sky_cua_state_dir_with_env(env)?.join("portal-tokens.json"))
}

pub fn approvals_path() -> io::Result<PathBuf> {
    approvals_path_with_env(&Env::process())
}

pub fn approvals_path_with_env(env: &Env) -> io::Result<PathBuf> {
    Ok(sky_cua_state_dir_with_env(env)?.join("approvals.json"))
}

#[must_use]
pub fn appshot_artifacts_dir() -> PathBuf {
    appshot_artifacts_dir_with_env(&Env::process())
}

#[must_use]
pub fn appshot_artifacts_dir_with_env(env: &Env) -> PathBuf {
    runtime_artifacts_root(env).join("appshots")
}

#[must_use]
pub fn capture_artifacts_dir() -> PathBuf {
    capture_artifacts_dir_with_env(&Env::process())
}

#[must_use]
pub fn capture_artifacts_dir_with_env(env: &Env) -> PathBuf {
    runtime_artifacts_root(env).join("captures")
}

fn runtime_artifacts_root(env: &Env) -> PathBuf {
    if let Some(runtime_dir) = env.var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        return runtime_dir.join("sky-cua");
    }
    std::env::temp_dir().join(format!("sky-cua-uid-{}", current_uid()))
}

/// Default location for the Codex browser-control compatibility socket.
///
/// Mirrors the path the installers historically injected
/// (`SKY_CUA_CODEX_BROWSER_SOCKET_PATH`): `$XDG_RUNTIME_DIR/sky-cua/codex-browser.sock`,
/// falling back to `/tmp/sky-cua/codex-browser.sock` when `XDG_RUNTIME_DIR` is
/// unset. The env var and the machine `[browser_control].codex_socket_path`
/// remain overrides; this is only the value the runtime uses when neither is
/// configured, so the compat listener works without the MCP config forwarding
/// the path explicitly.
#[must_use]
pub fn codex_browser_socket_path() -> PathBuf {
    codex_browser_socket_path_with_env(&Env::process())
}

#[must_use]
pub fn codex_browser_socket_path_with_env(env: &Env) -> PathBuf {
    if let Some(runtime_dir) = env.var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        return runtime_dir.join("sky-cua").join("codex-browser.sock");
    }
    std::env::temp_dir()
        .join("sky-cua")
        .join("codex-browser.sock")
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `geteuid` is a simple libc query with no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_socket_path_uses_stable_default_name() {
        let env = Env::empty().with("XDG_RUNTIME_DIR", "/tmp/sky-cua-runtime-test");

        let first = service_socket_path_with_env(&env);
        let second = service_socket_path_with_env(&env);

        assert_eq!(
            first,
            PathBuf::from("/tmp/sky-cua-runtime-test/sky-cua/service.sock")
        );
        assert_eq!(second, first);
    }

    #[test]
    fn service_socket_path_env_override_wins() {
        let env = Env::process().with(SERVICE_SOCKET_PATH_ENV, "/tmp/sky-cua-custom.sock");
        assert_eq!(
            service_socket_path_with_env(&env),
            PathBuf::from("/tmp/sky-cua-custom.sock")
        );
    }

    #[test]
    fn overlay_host_tcp_addr_defaults_to_service_port_plus_one() {
        let env = Env::empty().with(SERVICE_TCP_ADDR_ENV, "127.0.0.1:50000");
        assert_eq!(overlay_host_tcp_addr_with_env(&env), "127.0.0.1:50001");
    }

    #[test]
    fn overlay_host_tcp_addr_env_override_wins() {
        let env = Env::process().with(OVERLAY_HOST_TCP_ADDR_ENV, "127.0.0.1:50123");
        assert_eq!(overlay_host_tcp_addr_with_env(&env), "127.0.0.1:50123");
    }

    #[test]
    fn phone_direct_state_path_is_stable_and_cwd_independent() {
        let state_env = if cfg!(windows) {
            "LOCALAPPDATA"
        } else {
            "XDG_STATE_HOME"
        };
        let root = std::env::temp_dir().join("sky-cua-state-test");
        let absolute = std::env::temp_dir().join("override/direct.json");
        let env = Env::empty().with(state_env, &root);
        let resolve =
            |configured| phone_direct_state_path_with_env(configured, &env).expect("state path");

        assert_eq!(resolve(None), root.join("sky-cua/phone-direct-state.json"));
        assert_eq!(
            resolve(Some("nested/direct.json")),
            root.join("sky-cua/nested/direct.json")
        );
        assert_eq!(resolve(Some(absolute.to_str().unwrap())), absolute);
    }
}
