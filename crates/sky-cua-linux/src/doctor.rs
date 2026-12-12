use std::{env, fs, path::Path, path::PathBuf, process::Command};

use sky_cua_platform::model::{
    BrowserIntegrationReport, DoctorAccessibilityReport, DoctorCheck, DoctorDisplayTopologyReport,
    DoctorInputReport, DoctorPlatformReport, DoctorPortalReport, DoctorReadiness, DoctorReport,
    DoctorSessionEnvReport, DoctorSessionPresenceReport, DoctorWindowingReport, EnvironmentInfo,
    InputBackendKind, WindowBackendProbe,
};

use crate::{session_env, virtual_input, windowing};

pub fn build_doctor_report(
    environment: EnvironmentInfo,
    session_env_report: DoctorSessionEnvReport,
) -> DoctorReport {
    build_doctor_report_with_session_presence(
        environment,
        None,
        session_env_report,
        Some(DoctorSessionPresenceReport::unsupported("none")),
    )
}

pub fn build_doctor_report_with_session_presence(
    environment: EnvironmentInfo,
    display_topology: Option<DoctorDisplayTopologyReport>,
    session_env_report: DoctorSessionEnvReport,
    session_presence: Option<DoctorSessionPresenceReport>,
) -> DoctorReport {
    let window_probes = windowing::probe_backends(&environment);
    let can_list_windows = window_probes.iter().any(|probe| probe.can_list_windows);
    let can_target_windows = window_probes.iter().any(|probe| probe.can_focus_windows);
    let kwin_can_list = window_probes
        .iter()
        .any(|probe| probe.id == "kwin" && probe.ok);
    let kwin_can_activate = window_probes
        .iter()
        .any(|probe| probe.id == "kwin" && probe.can_focus_apps);
    let accessibility = accessibility_report();
    let input = input_report(environment.input_backend.clone());
    let portal = portal_report(&environment);
    let browser_integration = browser_report();

    let mut checks = vec![
        DoctorCheck {
            name: "semantic_backend".to_string(),
            ok: environment.semantic_backend != sky_cua_platform::model::SemanticBackendKind::None,
            detail: format!("{:?}", environment.semantic_backend),
        },
        DoctorCheck {
            name: "capture_backend".to_string(),
            ok: environment.capture_backend != sky_cua_platform::model::CaptureBackendKind::None,
            detail: format!("{:?}", environment.capture_backend),
        },
        DoctorCheck {
            name: "input_backend".to_string(),
            ok: environment.input_backend != InputBackendKind::None,
            detail: format!("{:?}", environment.input_backend),
        },
        DoctorCheck {
            name: "windowing_backend".to_string(),
            ok: can_list_windows,
            detail: window_probes
                .iter()
                .map(|probe| format!("{}={}", probe.id, probe.ok))
                .collect::<Vec<_>>()
                .join(", "),
        },
        display_topology_check(display_topology.as_ref(), &environment),
    ];
    checks.push(accessibility.toolkit_accessibility.clone());
    checks.push(accessibility.at_spi_enabled.clone());
    // `busctl status` asks the bus driver and never starts the portal;
    // introspecting the portal's well-known name would D-Bus-activate it, so
    // the interface checks only run against an already running portal.
    let portal_bus = bus_name_check("org.freedesktop.portal.Desktop");
    let portal_running = portal_bus.ok;
    checks.push(portal_bus);
    checks.push(portal_interface_check(
        "org.freedesktop.portal.RemoteDesktop",
        portal_running,
    ));
    checks.push(portal_interface_check(
        "org.freedesktop.portal.ScreenCast",
        portal_running,
    ));
    checks.push(gnome_shell_version_check());
    checks.push(session_env_check());

    let can_build_accessibility_tree = can_build_accessibility_tree(&accessibility);
    let can_capture_screen =
        environment.capture_backend != sky_cua_platform::model::CaptureBackendKind::None;
    let can_send_input = environment.input_backend != InputBackendKind::None;
    let can_inhibit_presence = session_presence
        .as_ref()
        .is_some_and(|report| report.inhibit_lock.ok || report.inhibit_suspend.ok);
    let can_unlock_session = session_presence
        .as_ref()
        .is_some_and(|report| report.unlock.ok && report.lock_state_readable.ok);
    let blockers = readiness_blockers(
        can_build_accessibility_tree,
        can_capture_screen,
        can_send_input,
        can_list_windows,
        can_target_windows,
    );
    let recommended_next_step = if blockers.is_empty() {
        "Computer Use desktop integrations are ready.".to_string()
    } else if !can_build_accessibility_tree {
        "Run setup_accessibility, then restart target applications.".to_string()
    } else if !can_capture_screen && let Some(cause) = capture_unavailable(&environment) {
        cause.to_error().message
    } else if kwin_can_list && !can_target_windows {
        "KWin/Plasma can list windows, but KWin scripting (org.kde.KWin /Scripting on the session bus) is unavailable, so activate_window, focused_window, and verified targeted keyboard input are not supported.".to_string()
    } else if !can_target_windows {
        "Run setup_window_targeting on GNOME or install the session-specific window backend tools."
            .to_string()
    } else {
        format!("{}.", blockers.join(". "))
    };

    let note = if can_list_windows {
        if window_probes.iter().any(|p| p.id == "cosmic" && p.ok) {
            "A COSMIC Wayland window backend is available for list_windows, focused_window, and targeted input verification.".to_string()
        } else if kwin_can_list && kwin_can_activate {
            "A KWin/Plasma window backend is available for list_windows, focused_window, and verified activate_window via KWin scripting.".to_string()
        } else if kwin_can_list {
            "A KWin/Plasma window backend is available for list_windows; KWin scripting is unavailable, so activate_window, focused_window, and targeted input verification are unavailable.".to_string()
        } else if window_probes.iter().any(|p| p.id == "hyprland" && p.ok) {
            "A Hyprland window backend is available for list_windows, focused_window, and targeted input verification.".to_string()
        } else {
            "A GNOME window listing backend is available for list_windows, focused_window, and targeted input verification.".to_string()
        }
    } else {
        "Window listing is unavailable or denied. Computer Use can still use screenshots, AT-SPI, and global ydotool input, but targeted window input cannot be verified. On GNOME, run setup_window_targeting to install the optional GNOME Shell extension backend. On COSMIC, ensure the bundled COSMIC helper is present and can connect to the session. On KDE/Plasma, ensure KWin exposes org.kde.KWin scripting on the session bus. On Hyprland, ensure hyprctl is available in the session.".to_string()
    };

    DoctorReport {
        environment: environment.clone(),
        checks,
        readiness: DoctorReadiness {
            can_register_mcp_tools: true,
            can_build_accessibility_tree,
            can_capture_screen,
            can_send_input,
            can_list_windows,
            can_target_windows,
            can_inhibit_presence,
            can_unlock_session,
            recommended_next_step,
            blockers,
        },
        platform: Some(DoctorPlatformReport {
            os: env::consts::OS.to_string(),
            arch: env::consts::ARCH.to_string(),
            session_kind: environment.session_kind.clone(),
            xdg_session_type: environment.xdg_session_type.clone(),
            desktop_environment: environment.desktop_environment.clone(),
            compositor: environment.compositor.clone(),
            display: environment.display.clone(),
            wayland_display: environment.wayland_display.clone(),
        }),
        display_topology,
        session_env: Some(session_env_report),
        portal: Some(portal),
        accessibility: Some(accessibility),
        windowing: Some(DoctorWindowingReport {
            probes: window_probes
                .into_iter()
                .map(|probe| WindowBackendProbe {
                    id: probe.id.to_string(),
                    ok: probe.ok,
                    can_list_windows: probe.can_list_windows,
                    can_focus_apps: probe.can_focus_apps,
                    can_focus_windows: probe.can_focus_windows,
                    detail: probe.detail,
                })
                .collect(),
            can_list_windows,
            can_focus_windows: can_target_windows,
            detail: windowing_detail(can_list_windows, can_target_windows),
            note,
        }),
        input: Some(input),
        browser_integration: Some(browser_integration),
        session_presence,
    }
}

fn display_topology_check(
    display_topology: Option<&DoctorDisplayTopologyReport>,
    environment: &EnvironmentInfo,
) -> DoctorCheck {
    let display_count =
        display_topology.map_or(environment.displays.len(), |report| report.display_count);
    let detail = display_topology.map_or_else(
        || format!("{display_count} display(s) present; no probe report attached"),
        |report| report.detail.clone(),
    );
    DoctorCheck {
        name: "display_topology".to_string(),
        ok: display_count > 0,
        detail,
    }
}

fn session_env_check() -> DoctorCheck {
    let ok = session_env::required_session_env_present();
    DoctorCheck {
        name: "session_env".to_string(),
        ok,
        detail: if ok {
            "display, runtime dir, and session bus are available after repair".to_string()
        } else {
            "desktop session env is incomplete after repair".to_string()
        },
    }
}

fn readiness_blockers(
    can_build_accessibility_tree: bool,
    can_capture_screen: bool,
    can_send_input: bool,
    can_list_windows: bool,
    can_target_windows: bool,
) -> Vec<String> {
    let mut blockers = Vec::new();
    if !can_build_accessibility_tree {
        blockers.push("AT-SPI semantic accessibility is unavailable".to_string());
    }
    if !can_capture_screen {
        blockers.push("No screenshot/capture backend is available".to_string());
    }
    if !can_send_input {
        blockers.push("No physical input backend is available".to_string());
    }
    if !can_list_windows {
        blockers.push("No native window-listing backend is available".to_string());
    }
    if !can_target_windows {
        blockers.push("No exact window-targeting backend is available".to_string());
    }
    blockers
}

fn windowing_detail(can_list_windows: bool, can_target_windows: bool) -> String {
    if can_list_windows && can_target_windows {
        "At least one window backend supports listing and exact targeting".to_string()
    } else if can_list_windows {
        "At least one window backend supports listing, but no exact window-targeting backend is available"
            .to_string()
    } else {
        windowing::registry::WINDOW_PERMISSION_HINT.to_string()
    }
}

fn portal_report(environment: &EnvironmentInfo) -> DoctorPortalReport {
    let caps = &environment.portal_capabilities;
    DoctorPortalReport {
        screencast_version: caps.screencast_version,
        remote_desktop_version: caps.remote_desktop_version,
        screenshot_version: caps.screenshot_version,
        input_capture_version: None,
        detail: format!(
            "screencast={:?}, remote_desktop={:?}, screenshot={:?}",
            caps.screencast_version, caps.remote_desktop_version, caps.screenshot_version
        ),
        capture_unavailable: capture_unavailable(environment)
            .map(crate::portal::readiness::CaptureUnavailable::to_doctor),
    }
}

/// The recorded cause, only while the environment really has no capture
/// backend.
fn capture_unavailable(
    environment: &EnvironmentInfo,
) -> Option<crate::portal::readiness::CaptureUnavailable> {
    (environment.capture_backend == sky_cua_platform::model::CaptureBackendKind::None)
        .then(crate::portal::readiness::last_capture_unavailable)
        .flatten()
}

fn accessibility_report() -> DoctorAccessibilityReport {
    DoctorAccessibilityReport {
        atspi_bus: atspi_bus_check(),
        toolkit_accessibility: toolkit_accessibility_check(),
        at_spi_enabled: at_spi_enabled_check(),
        screen_reader: screen_reader_check(),
    }
}

fn atspi_bus_check() -> DoctorCheck {
    let output = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.a11y.Bus",
            "--object-path",
            "/org/a11y/bus",
            "--method",
            "org.a11y.Bus.GetAddress",
        ])
        .output();
    command_check("atspi_bus", output, "AT-SPI bus address is available")
}

pub fn toolkit_accessibility_check() -> DoctorCheck {
    let output = Command::new("gsettings")
        .args([
            "get",
            "org.gnome.desktop.interface",
            "toolkit-accessibility",
        ])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
            DoctorCheck {
                name: "toolkit_accessibility".to_string(),
                ok: value == "true",
                detail: value,
            }
        }
        other => command_check(
            "toolkit_accessibility",
            other,
            "gsettings toolkit-accessibility unavailable",
        ),
    }
}

fn at_spi_enabled_check() -> DoctorCheck {
    let output = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.a11y.Bus",
            "--object-path",
            "/org/a11y/bus",
            "--method",
            "org.freedesktop.DBus.Properties.Get",
            "org.a11y.Status",
            "IsEnabled",
        ])
        .output();
    at_spi_enabled_from_output(output)
}

/// `ok` reflects the property value, not merely that `gdbus` ran: Qt and
/// Chromium key AT-SPI registration off `IsEnabled`, so `(<false>,)` means no
/// tree will be exposed regardless of the GNOME `toolkit-accessibility` key.
fn at_spi_enabled_from_output(output: std::io::Result<std::process::Output>) -> DoctorCheck {
    let mut check = command_check("at_spi_enabled", output, "AT-SPI is enabled");
    check.ok = check.ok && check.detail.contains("<true>");
    check
}

fn screen_reader_check() -> DoctorCheck {
    let output = Command::new("gsettings")
        .args([
            "get",
            "org.gnome.desktop.a11y.applications",
            "screen-reader-enabled",
        ])
        .output();
    command_check("screen_reader", output, "screen reader setting is readable")
}

fn input_report(backend: InputBackendKind) -> DoctorInputReport {
    DoctorInputReport {
        backend,
        linux_virtual_input: linux_virtual_input_check(),
        ydotool: binary_check("ydotool"),
        ydotoold: process_check("ydotoold"),
        ydotool_socket: ydotool_socket_check(),
        xdotool: binary_check("xdotool"),
        uinput: path_check("uinput", "/dev/uinput"),
    }
}

fn linux_virtual_input_check() -> DoctorCheck {
    match virtual_input::probe_virtual_input() {
        Ok(probe) => {
            let mut details = vec![format!(
                "adapter={}",
                match probe.adapter {
                    virtual_input::VirtualInputAdapterKind::PrivilegedHelper => "privileged_helper",
                    virtual_input::VirtualInputAdapterKind::Ydotool => "ydotool",
                }
            )];
            if let Some(path) = probe.helper_socket_path.as_ref() {
                details.push(format!("helper_socket={}", path.display()));
            }
            if let Some(path) = probe.socket_path.as_ref() {
                details.push(format!("ydotool_socket={}", path.display()));
            }
            DoctorCheck {
                name: "linux_virtual_input".to_string(),
                ok: true,
                detail: details.join(", "),
            }
        }
        Err(unavailable) => DoctorCheck {
            name: "linux_virtual_input".to_string(),
            ok: false,
            detail: unavailable.reason,
        },
    }
}

fn ydotool_socket_check() -> DoctorCheck {
    let mut checked = Vec::new();
    for candidate in ydotool_socket_candidates() {
        match socket_connect_result(&candidate) {
            Ok(()) => {
                return DoctorCheck {
                    name: "ydotool_socket".to_string(),
                    ok: true,
                    detail: format!("connectable: {}", candidate.display()),
                };
            }
            Err(detail) => checked.push(detail),
        }
    }
    DoctorCheck {
        name: "ydotool_socket".to_string(),
        ok: false,
        detail: format!("no connectable ydotool socket ({})", checked.join("; ")),
    }
}

fn browser_report() -> BrowserIntegrationReport {
    // Distros ship Chrome-family browsers under different executable names
    // (Arch installs Brave as `brave`, Debian/Fedora as `brave-browser`), so
    // each family probes a candidate list instead of one hardcoded name.
    BrowserIntegrationReport {
        chrome: binary_check_any(
            "chrome",
            &[
                "google-chrome",
                "google-chrome-stable",
                "google-chrome-beta",
            ],
        ),
        chromium: binary_check_any("chromium", &["chromium", "chromium-browser"]),
        brave: binary_check_any(
            "brave",
            &[
                "brave-browser",
                "brave",
                "brave-browser-stable",
                "brave-browser-nightly",
                "brave-nightly",
                "brave-origin",
            ],
        ),
        native_host_manifest: native_host_manifest_check(),
    }
}

fn binary_check_any(name: &str, candidates: &[&str]) -> DoctorCheck {
    for candidate in candidates {
        let check = binary_check(candidate);
        if check.ok {
            return DoctorCheck {
                name: name.to_string(),
                ok: true,
                detail: check.detail,
            };
        }
    }
    DoctorCheck {
        name: name.to_string(),
        ok: false,
        detail: format!(
            "no executable found on PATH (tried {})",
            candidates.join(", ")
        ),
    }
}

fn native_host_manifest_check() -> DoctorCheck {
    let Some(home) = env::var_os("HOME").filter(|home| !home.is_empty()) else {
        return DoctorCheck {
            name: "native_host_manifest".to_string(),
            ok: false,
            detail: "HOME is unavailable; native host registration could not be verified"
                .to_string(),
        };
    };
    native_host_manifest_check_for_home(Path::new(&home))
}

fn native_host_manifest_check_for_home(home: &Path) -> DoctorCheck {
    let candidates = [
        ("Chrome", ".config/google-chrome"),
        ("Chromium", ".config/chromium"),
        ("Brave", ".config/BraveSoftware/Brave-Browser"),
        (
            "Brave Nightly",
            ".config/BraveSoftware/Brave-Browser-Nightly",
        ),
        ("Brave-Origin", ".config/BraveSoftware/Brave-Origin"),
    ];
    let mut details = Vec::new();
    let mut all_registered = true;
    for (browser, relative_dir) in candidates {
        let browser_dir = home.join(relative_dir);
        if !browser_dir.is_dir() {
            continue;
        }
        let manifest = browser_dir.join("NativeMessagingHosts/com.openai.codexextension.json");
        let registered = manifest.is_file();
        all_registered &= registered;
        details.push(format!(
            "{browser}: {} ({})",
            if registered { "registered" } else { "missing" },
            manifest.display()
        ));
    }
    DoctorCheck {
        name: "native_host_manifest".to_string(),
        ok: !details.is_empty() && all_registered,
        detail: if details.is_empty() {
            "No supported browser data directories found; native host registration could not be verified"
                .to_string()
        } else {
            details.join("; ")
        },
    }
}

fn binary_check(binary: &str) -> DoctorCheck {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v -- \"$1\"")
        .arg("binary_check")
        .arg(binary)
        .output();
    command_check(binary, output, &format!("{binary} is available"))
}

fn process_check(name: &str) -> DoctorCheck {
    let ok = fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            fs::read_to_string(entry.path().join("comm")).is_ok_and(|comm| comm.trim() == name)
        });
    DoctorCheck {
        name: name.to_string(),
        ok,
        detail: if ok {
            format!("{name} is running")
        } else {
            format!("{name} is not running")
        },
    }
}

fn path_check(name: &str, path: &str) -> DoctorCheck {
    let ok = PathBuf::from(path).exists();
    DoctorCheck {
        name: name.to_string(),
        ok,
        detail: if ok {
            format!("{path} exists")
        } else {
            format!("{path} is missing")
        },
    }
}

fn command_check(
    name: &str,
    output: std::io::Result<std::process::Output>,
    ok_detail: &str,
) -> DoctorCheck {
    match output {
        Ok(output) if output.status.success() => DoctorCheck {
            name: name.to_string(),
            ok: true,
            detail: {
                let detail = format_command_output(&output.stdout, &output.stderr, "");
                if detail.is_empty() {
                    ok_detail.to_string()
                } else {
                    detail
                }
            },
        },
        Ok(output) => DoctorCheck {
            name: name.to_string(),
            ok: false,
            detail: {
                let detail = format_command_output(&output.stdout, &output.stderr, "");
                if detail.is_empty() {
                    format!("command exited with {}", output.status)
                } else {
                    detail
                }
            },
        },
        Err(error) => DoctorCheck {
            name: name.to_string(),
            ok: false,
            detail: error.to_string(),
        },
    }
}

pub(crate) fn format_command_output(stdout: &[u8], stderr: &[u8], fallback: &str) -> String {
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    fallback.to_string()
}

/// Requires session `IsEnabled`; the GNOME `toolkit-accessibility` key alone
/// is not enough (on GNOME the bus launcher mirrors it into `IsEnabled`, and
/// elsewhere nothing reads it once the D-Bus property is readable).
pub(crate) fn can_build_accessibility_tree(accessibility: &DoctorAccessibilityReport) -> bool {
    accessibility.atspi_bus.ok && accessibility.at_spi_enabled.ok
}

fn ydotool_socket_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(value) = env::var("YDOTOOL_SOCKET")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        candidates.push(PathBuf::from(value));
    }
    if let Some(runtime_socket) =
        session_env::xdg_runtime_dir().map(|runtime| runtime.join(".ydotool_socket"))
    {
        candidates.push(runtime_socket);
    }
    candidates.push(PathBuf::from("/tmp/.ydotool_socket"));
    candidates
}

fn socket_connect_result(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("missing: {}", path.display()));
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        return Ok(());
    }
    if let Ok(sock) = std::os::unix::net::UnixDatagram::unbound()
        && sock.connect(path).is_ok()
    {
        return Ok(());
    }
    Err(format!("{}: not connectable", path.display()))
}

fn gnome_shell_version_check() -> DoctorCheck {
    run_command("gnome_shell_version", "gnome-shell", &["--version"], false)
}

fn bus_name_check(name: &str) -> DoctorCheck {
    run_command(name, "busctl", &["--user", "status", name], true)
}

fn portal_interface_check(interface: &str, portal_running: bool) -> DoctorCheck {
    if !portal_running {
        return DoctorCheck {
            name: interface.to_string(),
            ok: false,
            detail: "xdg-desktop-portal is not running; doctor does not start it (the first capture starts it once the desktop session is ready)".to_string(),
        };
    }
    run_command(
        interface,
        "busctl",
        &[
            "--user",
            "introspect",
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            interface,
        ],
        true,
    )
}

fn run_command(name: &str, command: &str, args: &[&str], with_session_bus: bool) -> DoctorCheck {
    let mut cmd = Command::new(command);
    cmd.args(args);
    if with_session_bus {
        if let Some(address) = session_env::dbus_session_address() {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", address);
        }
        if let Some(runtime) = session_env::xdg_runtime_dir() {
            cmd.env("XDG_RUNTIME_DIR", runtime);
        }
    }
    match cmd.output() {
        Ok(output) if output.status.success() => {
            let detail = String::from_utf8_lossy(&output.stdout).trim().to_string();
            DoctorCheck {
                name: name.to_string(),
                ok: true,
                detail: if detail.is_empty() {
                    "ok".into()
                } else {
                    detail
                },
            }
        }
        Ok(output) => {
            let detail = format_command_output(&output.stdout, &output.stderr, "");
            DoctorCheck {
                name: name.to_string(),
                ok: false,
                detail: if detail.is_empty() {
                    format!("exit status {}", output.status)
                } else {
                    detail
                },
            }
        }
        Err(error) => DoctorCheck {
            name: name.to_string(),
            ok: false,
            detail: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NativeHostTestHome(PathBuf);

    impl NativeHostTestHome {
        fn new() -> Self {
            let path = env::temp_dir().join(format!(
                "sky-cua-native-host-doctor-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).expect("create native host test home");
            Self(path)
        }

        fn register(&self, browser_dir: &str) {
            let directory = self.0.join(browser_dir).join("NativeMessagingHosts");
            fs::create_dir_all(&directory).expect("create native host directory");
            fs::write(directory.join("com.openai.codexextension.json"), "{}")
                .expect("write native host manifest");
        }
    }

    impl Drop for NativeHostTestHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn native_host_manifest_requires_nightly_registration_even_when_chrome_is_registered() {
        let home = NativeHostTestHome::new();
        home.register(".config/google-chrome");
        let nightly = ".config/BraveSoftware/Brave-Browser-Nightly";
        fs::create_dir_all(home.0.join(nightly)).expect("create Nightly data directory");

        let missing = native_host_manifest_check_for_home(&home.0);
        assert!(!missing.ok);
        assert_eq!(missing.name, "native_host_manifest");
        assert!(missing.detail.contains("Chrome: registered"));
        assert!(missing.detail.contains("Brave Nightly: missing"));
        assert!(missing.detail.contains(&format!(
            "{nightly}/NativeMessagingHosts/com.openai.codexextension.json"
        )));

        home.register(nightly);
        let registered = native_host_manifest_check_for_home(&home.0);
        assert!(registered.ok, "{}", registered.detail);
        assert!(registered.detail.contains("Chrome: registered"));
        assert!(registered.detail.contains("Brave Nightly: registered"));
        assert!(!registered.detail.contains("missing"));
    }

    #[test]
    fn native_host_manifest_checks_each_supported_browser_directory() {
        for (browser, directory) in [
            ("Chrome", ".config/google-chrome"),
            ("Chromium", ".config/chromium"),
            ("Brave", ".config/BraveSoftware/Brave-Browser"),
            (
                "Brave Nightly",
                ".config/BraveSoftware/Brave-Browser-Nightly",
            ),
            ("Brave-Origin", ".config/BraveSoftware/Brave-Origin"),
        ] {
            let home = NativeHostTestHome::new();
            fs::create_dir_all(home.0.join(directory)).expect("create browser data directory");
            let missing = native_host_manifest_check_for_home(&home.0);
            assert!(!missing.ok, "{browser}");
            assert!(missing.detail.contains(&format!("{browser}: missing")));

            home.register(directory);
            let registered = native_host_manifest_check_for_home(&home.0);
            assert!(registered.ok, "{}", registered.detail);
            assert!(
                registered
                    .detail
                    .contains(&format!("{browser}: registered"))
            );
        }
    }

    #[test]
    fn native_host_manifest_does_not_report_success_without_browser_directories() {
        let home = NativeHostTestHome::new();
        let check = native_host_manifest_check_for_home(&home.0);

        assert!(!check.ok);
        assert!(
            check
                .detail
                .contains("No supported browser data directories")
        );
        assert!(check.detail.contains("could not be verified"));
    }

    fn accessibility_report(
        at_spi_bus: DoctorCheck,
        toolkit_accessibility: DoctorCheck,
        at_spi_enabled: DoctorCheck,
    ) -> DoctorAccessibilityReport {
        DoctorAccessibilityReport {
            atspi_bus: at_spi_bus,
            toolkit_accessibility,
            at_spi_enabled,
            screen_reader: DoctorCheck {
                name: "screen_reader".to_string(),
                ok: false,
                detail: "(<false>,)".to_string(),
            },
        }
    }

    #[test]
    fn binary_check_any_reports_later_candidate_under_probe_name() {
        let check = binary_check_any("brave", &["definitely-not-a-real-browser-xyz", "sh"]);

        assert!(check.ok);
        assert_eq!(check.name, "brave");
        assert!(check.detail.ends_with("/sh"), "detail: {}", check.detail);
    }

    #[test]
    fn binary_check_any_lists_tried_candidates_when_none_resolve() {
        let check = binary_check_any(
            "brave",
            &["definitely-not-a-real-browser-xyz", "also-not-real-abc"],
        );

        assert!(!check.ok);
        assert_eq!(check.name, "brave");
        assert_eq!(
            check.detail,
            "no executable found on PATH (tried definitely-not-a-real-browser-xyz, also-not-real-abc)"
        );
    }

    #[test]
    fn readiness_blocks_when_window_listing_exists_without_targeting() {
        let blockers = readiness_blockers(true, true, true, true, false);

        assert_eq!(
            blockers,
            vec!["No exact window-targeting backend is available".to_string()]
        );
    }

    #[test]
    fn windowing_detail_distinguishes_listing_from_exact_targeting() {
        assert_eq!(
            windowing_detail(true, false),
            "At least one window backend supports listing, but no exact window-targeting backend is available"
        );
        assert_eq!(
            windowing_detail(true, true),
            "At least one window backend supports listing and exact targeting"
        );
    }

    #[test]
    fn accessibility_tree_requires_reachable_at_spi_bus() {
        let report = accessibility_report(
            DoctorCheck {
                name: "atspi_bus".to_string(),
                ok: false,
                detail: "permission denied".to_string(),
            },
            DoctorCheck {
                name: "toolkit_accessibility".to_string(),
                ok: true,
                detail: "true".to_string(),
            },
            DoctorCheck {
                name: "at_spi_enabled".to_string(),
                ok: false,
                detail: "(<false>,)".to_string(),
            },
        );

        assert!(!can_build_accessibility_tree(&report));
    }

    #[test]
    fn toolkit_accessibility_alone_does_not_make_the_tree_ready() {
        let report = accessibility_report(
            DoctorCheck {
                name: "atspi_bus".to_string(),
                ok: true,
                detail: "('unix:path=/run/user/1000/at-spi/bus',)".to_string(),
            },
            DoctorCheck {
                name: "toolkit_accessibility".to_string(),
                ok: true,
                detail: "true".to_string(),
            },
            DoctorCheck {
                name: "at_spi_enabled".to_string(),
                ok: false,
                detail: "(<false>,)".to_string(),
            },
        );

        assert!(!can_build_accessibility_tree(&report));
    }

    #[test]
    fn accessibility_tree_is_ready_when_bus_and_at_spi_enabled_are_true() {
        let report = accessibility_report(
            DoctorCheck {
                name: "atspi_bus".to_string(),
                ok: true,
                detail: "('unix:path=/run/user/1000/at-spi/bus',)".to_string(),
            },
            DoctorCheck {
                name: "toolkit_accessibility".to_string(),
                ok: false,
                detail: "false".to_string(),
            },
            DoctorCheck {
                name: "at_spi_enabled".to_string(),
                ok: true,
                detail: "(<true>,)".to_string(),
            },
        );

        assert!(can_build_accessibility_tree(&report));
    }

    #[test]
    fn portal_interface_check_never_introspects_a_stopped_portal() {
        let check = portal_interface_check("org.freedesktop.portal.ScreenCast", false);
        assert!(!check.ok);
        assert!(check.detail.contains("does not start it"));
    }

    #[test]
    fn at_spi_enabled_check_reads_the_property_value() {
        use std::os::unix::process::ExitStatusExt;
        let output = |stdout: &str| {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            })
        };
        let disabled = at_spi_enabled_from_output(output("(<false>,)\n"));
        assert!(!disabled.ok);
        assert_eq!(disabled.detail, "(<false>,)");
        assert!(at_spi_enabled_from_output(output("(<true>,)\n")).ok);
        assert!(!at_spi_enabled_from_output(Err(std::io::Error::other("no gdbus"))).ok);
    }

    #[test]
    fn ydotool_socket_connect_succeeds_against_bound_unix_socket() {
        let dir = std::env::temp_dir().join(format!(
            "sky-cua-diagnostics-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diagnostics dir");
        let socket = dir.join("ydotool.sock");
        let listener =
            std::os::unix::net::UnixListener::bind(&socket).expect("bind temp diagnostics socket");

        let result = socket_connect_result(&socket);

        assert!(result.is_ok(), "{result:?}");
        drop(listener);

        let socket = dir.join("datagram.sock");
        let datagram = std::os::unix::net::UnixDatagram::bind(&socket).unwrap();
        let result = socket_connect_result(&socket);
        assert!(result.is_ok(), "{result:?}");
        drop(datagram);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ydotool_socket_connect_fails_when_socket_missing() {
        let missing = PathBuf::from("/tmp/sky-cua-test-missing-ydotool-socket.sock");
        let result = socket_connect_result(&missing);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("missing"));
    }
}
