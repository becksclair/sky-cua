//! The throwaway headless X server and process-environment guard shared by the
//! isolated-desktop tests.
//!
//! These tests change process-global environment variables. Nextest runs each
//! test in its own process, so nothing else reads or writes that environment at
//! the same time. The two tests also run side by side, so each takes its display
//! number from its own range.

use std::env;
use std::ffi::{OsStr, OsString};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Which headless X server provider the host offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayProvider {
    Xpra,
    Xvfb,
}

impl DisplayProvider {
    /// Prefer xpra (the production isolated-desktop provider); fall back to Xvfb.
    pub fn detect() -> Option<Self> {
        if command_available("xpra") {
            Some(Self::Xpra)
        } else if command_available("Xvfb") {
            Some(Self::Xvfb)
        } else {
            None
        }
    }
}

pub fn command_available(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// A throwaway X server, torn down when dropped, so a panic mid-test still
/// reaps the server and its lock file. Teardown filters strictly by the display
/// number `:N`; it never uses a broad `pkill -f` pattern (the spike's footgun
/// that killed the running shell).
pub struct HeadlessDisplay {
    pub provider: DisplayProvider,
    /// The display string, e.g. `":90"`.
    pub name: String,
    number: u32,
    server: Option<Child>,
    /// Stopping a display that is already gone makes xpra wait 20 seconds.
    stopped: bool,
}

impl HeadlessDisplay {
    /// Starts a server on the first free display number in `numbers` and waits
    /// until it answers. Panics if it cannot; the half-started server is reaped
    /// on unwind.
    pub fn start(provider: DisplayProvider, numbers: RangeInclusive<u32>) -> Self {
        let number = pick_free_display_number(numbers)
            .expect("a free X display number should exist for the throwaway server");
        let name = format!(":{number}");

        let server = spawn_server(provider, &name).unwrap_or_else(|error| {
            panic!("failed to start throwaway {provider:?} display {name}: {error}")
        });
        let display = Self {
            provider,
            name,
            number,
            server,
            stopped: false,
        };

        if let Err(error) = wait_for_display_ready(&display.name, Duration::from_secs(30)) {
            panic!(
                "throwaway display {} never became ready: {error}",
                display.name
            );
        }
        display
    }

    pub fn teardown(&mut self) {
        if std::mem::replace(&mut self.stopped, true) {
            return;
        }
        match self.provider {
            DisplayProvider::Xpra => {
                // `xpra stop :N` targets exactly the one display.
                let _ = Command::new("xpra").arg("stop").arg(&self.name).status();
            }
            DisplayProvider::Xvfb => {
                // Kill only the child we spawned (by handle, never by pattern).
                if let Some(mut server) = self.server.take() {
                    let _ = server.kill();
                    let _ = server.wait();
                }
            }
        }
        let _ = std::fs::remove_file(lock_path(self.number));
    }
}

impl Drop for HeadlessDisplay {
    fn drop(&mut self) {
        self.teardown();
    }
}

/// Picks a display number not currently claimed by a `/tmp/.X<N>-lock`, so the
/// throwaway server never collides with the user's real session or a concurrent
/// test run.
fn pick_free_display_number(mut numbers: RangeInclusive<u32>) -> Option<u32> {
    numbers.find(|number| !lock_path(*number).exists())
}

fn lock_path(number: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/.X{number}-lock"))
}

/// Starts the server and returns its handle, or `None` for xpra, which
/// daemonizes and is stopped by display name.
fn spawn_server(provider: DisplayProvider, display: &str) -> std::io::Result<Option<Child>> {
    match provider {
        DisplayProvider::Xpra => {
            // The flag set proven during the spike: a daemonized desktop server
            // running Openbox, with the noisy peripherals disabled.
            let status = Command::new("xpra")
                .arg("start-desktop")
                .arg(display)
                .args([
                    "--start=openbox",
                    "--daemon=yes",
                    "--notifications=no",
                    "--bell=no",
                    "--webcam=no",
                    "--pulseaudio=no",
                    "--mdns=no",
                    "--start-new-commands=no",
                    "--systemd-run=no",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "xpra start-desktop {display} exited with {status}"
                )));
            }
            Ok(None)
        }
        DisplayProvider::Xvfb => {
            // `-fp built-ins` gives the server its compiled-in core fonts, so
            // an Xlib client does not depend on font packages.
            Command::new("Xvfb")
                .arg(display)
                .args(["-screen", "0", "1920x1080x24", "-fp", "built-ins"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(Some)
        }
    }
}

/// Bounded poll on `xdpyinfo -display :N` until the server answers or the
/// deadline passes. No fixed sleep; the display is considered ready the instant
/// xdpyinfo succeeds.
fn wait_for_display_ready(display: &str, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if xdpyinfo_reachable(display) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "xdpyinfo -display {display} did not succeed within {timeout:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Whether `xdpyinfo -display <display>` succeeds (the X server is reachable).
pub fn xdpyinfo_reachable(display: &str) -> bool {
    Command::new("xdpyinfo")
        .arg("-display")
        .arg(display)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Restores the captured environment variables when dropped, so a test cannot
/// leak its sandbox env into the rest of the process, even on a panic.
pub struct EnvRestore(Vec<(&'static str, Option<OsString>)>);

impl EnvRestore {
    pub fn capture(keys: impl IntoIterator<Item = &'static str>) -> Self {
        Self(
            keys.into_iter()
                .map(|key| (key, env::var_os(key)))
                .collect(),
        )
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, value) in std::mem::take(&mut self.0) {
            match value {
                Some(value) => set_var(key, value),
                None => remove_var(key),
            }
        }
    }
}

pub fn set_var(name: &str, value: impl AsRef<OsStr>) {
    // SAFETY: no concurrent env access; see the module documentation.
    unsafe { env::set_var(name, value.as_ref()) }
}

pub fn remove_var(name: &str) {
    // SAFETY: see `set_var`.
    unsafe { env::remove_var(name) }
}
