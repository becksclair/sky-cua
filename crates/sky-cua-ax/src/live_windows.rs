//! Live checks of the window list against Accessibility focus.

use std::time::{Duration, Instant};

use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFRetained, CFString, CFType};

use crate::AxRuntime;
use crate::windows::{front_process_pid, list, window_to_model};

#[tokio::test]
#[ignore = "live desktop probe"]
async fn live_enumerate_windows() {
    let runtime = AxRuntime::new();
    let displays = sky_cua_macos_core::displays::enumerate_displays();
    let started = Instant::now();
    let windows = runtime.windows().await.rows;
    let first = started.elapsed();
    let started = Instant::now();
    let again = runtime.windows().await.rows;
    let second = started.elapsed();
    eprintln!(
        "enumerate_windows: {} windows, first call {first:?}, warm call {second:?} ({} windows)",
        windows.len(),
        again.len()
    );
    for window in &windows {
        let model = window_to_model(window, &displays);
        eprintln!(
            "z={:>2} id={:<6} pid={:<6} focused={:<5} app_id={:<40} title={:?} bounds=({}, {}, {}x{}) display={:?} exe={:?}",
            window.z_index,
            model.window_id,
            window.pid,
            window.focused,
            model.app_id.unwrap_or_default(),
            window.title,
            window.bounds.x,
            window.bounds.y,
            window.bounds.width,
            window.bounds.height,
            model.display.map(|display| display.display_id),
            window.executable,
        );
    }
    let titled = windows
        .iter()
        .filter(|window| window.title.is_some())
        .count();
    eprintln!("titled windows: {titled}/{}", windows.len());
    for raw in list::read_window_list() {
        if !list::is_application_window(&raw) {
            eprintln!(
                "filtered: id={} pid={} owner={:?} layer={} alpha={} bounds={:?} title={:?}",
                raw.window_id, raw.pid, raw.owner_name, raw.layer, raw.alpha, raw.bounds, raw.title
            );
        }
    }
    let mut timings = Vec::new();
    for _ in 0..20 {
        let started = Instant::now();
        let _ = runtime.windows().await.rows;
        timings.push(started.elapsed());
    }
    timings.sort();
    eprintln!(
        "20 warm calls: min {:?} median {:?} max {:?}",
        timings[0], timings[10], timings[19]
    );
}

/// Ground truth from a fresh process: `lsappinfo front`.
fn lsappinfo_front_pid() -> Option<i32> {
    let front = std::process::Command::new("lsappinfo")
        .arg("front")
        .output()
        .ok()?;
    let asn = String::from_utf8_lossy(&front.stdout).trim().to_string();
    let info = std::process::Command::new("lsappinfo")
        .args(["info", "-only", "pid", &asn])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&info.stdout);
    let after = text.split("pid").nth(1)?.split('=').nth(1)?.trim_start();
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn ax_focused_application_pid(system: &AXUIElement) -> Option<i32> {
    let attribute = CFString::from_static_str("AXFocusedApplication");
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `value` is a valid out-pointer; a returned value is +1.
    let error =
        unsafe { system.copy_attribute_value(&attribute, std::ptr::NonNull::from(&mut value)) };
    if error != AXError::Success || value.is_null() {
        return None;
    }
    // SAFETY: AXFocusedApplication is an AXUIElement returned at +1.
    let element: CFRetained<AXUIElement> =
        unsafe { CFRetained::from_raw(std::ptr::NonNull::new(value.cast_mut())?.cast()) };
    let mut pid: libc::pid_t = 0;
    // SAFETY: `pid` is a valid out-pointer.
    let error = unsafe { element.pid(std::ptr::NonNull::from(&mut pid)) };
    (error == AXError::Success).then_some(pid)
}

/// Samples the front-most application through every candidate source in
/// one long-lived process with no main run loop. `NSWorkspace` is read
/// through the same shared instance throughout, as a daemon would.
#[tokio::test]
#[ignore = "live desktop probe"]
async fn live_front_process_tracks_without_run_loop() {
    let runtime = AxRuntime::new();
    let workspace = NSWorkspace::sharedWorkspace();
    // SAFETY: creating the system-wide element has no preconditions.
    let system = unsafe { AXUIElement::new_system_wide() };
    let samples: usize = std::env::var("PROBE_SAMPLES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(10);
    for sample in 0..samples {
        let started = Instant::now();
        let get_front = front_process_pid();
        let get_front_cost = started.elapsed();
        let truth = lsappinfo_front_pid();
        let ns_workspace = workspace
            .frontmostApplication()
            .map(|app| app.processIdentifier());
        let started = Instant::now();
        let ax = ax_focused_application_pid(&system);
        let ax_cost = started.elapsed();
        let windows = runtime.windows().await.rows;
        let focused = windows.iter().find(|window| window.focused);
        let top = windows.first();
        // Activation resolves the pid through NSRunningApplication; check
        // that it finds applications launched after this process started.
        let running = get_front.map(|pid| {
            NSRunningApplication::runningApplicationWithProcessIdentifier(pid).map(|app| {
                app.bundleIdentifier()
                    .map_or_else(|| "<no bundle id>".to_string(), |id| id.to_string())
            })
        });
        eprintln!(
            "sample {sample}: lsappinfo={truth:?} GetFrontProcess={get_front:?} ({get_front_cost:?}) AX={ax:?} ({ax_cost:?}) NSWorkspace={ns_workspace:?} NSRunningApplication={running:?} focused_pid={:?} focused={:?} top_window_owner={:?}",
            focused.map(|window| window.pid),
            focused.map(|window| (
                window.window_id,
                window.owner_name.as_str(),
                window.title.as_deref()
            )),
            top.map(|window| (window.pid, window.owner_name.as_str())),
        );
        std::thread::sleep(Duration::from_secs(3));
    }
}
