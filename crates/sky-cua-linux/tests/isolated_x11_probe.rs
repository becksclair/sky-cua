//! Regression guard for the isolated-xpra-desktop env recipe.
//!
//! The feasibility spike proved a load-bearing finding: with `DISPLAY=:N` set,
//! `XDG_SESSION_TYPE=x11` set, `WAYLAND_DISPLAY` unset, and a reachable X server
//! on `:N`, the Linux backend selects the X11 lane (`session_kind=X11`,
//! `capture_backend=X11`, `input_backend=XTest`) even though
//! `detect_compositor()`'s system-wide `/proc` scan still sees the host's
//! `kwin_wayland`. The `XDG_SESSION_TYPE=x11` early-return in
//! `infer_session_kind` short-circuits the `/proc` vote.
//!
//! This test encodes that finding so a future change to `env_probe` cannot
//! silently break it. It is `#[cfg(unix)]` gated, spins a throwaway headless X
//! server (xpra preferred, Xvfb fallback), and skips cleanly when neither
//! provider is installed.
//!
//! It changes process-global `DISPLAY`/`XDG_SESSION_TYPE`/`WAYLAND_DISPLAY`, so
//! it needs nextest, which runs each test in its own process.

#![cfg(unix)]

mod common;

use sky_cua_linux::env_probe::probe_environment;
use sky_cua_platform::model::{CaptureBackendKind, InputBackendKind, SessionKind};

use common::{
    DisplayProvider, EnvRestore, HeadlessDisplay, command_available, remove_var, set_var,
};

#[test]
fn isolated_x11_env_recipe_selects_x11_lane() {
    let Some(provider) = DisplayProvider::detect() else {
        eprintln!(
            "skip: isolated_x11_env_recipe_selects_x11_lane requires a headless X server \
             (xpra or Xvfb); neither is installed"
        );
        return;
    };

    // xdpyinfo is the readiness probe and is also what the backend uses to
    // decide the X server is reachable; without it the probe cannot confirm the
    // X11 lane, so treat its absence as a skip rather than a failure.
    if !command_available("xdpyinfo") {
        eprintln!("skip: isolated_x11_env_recipe_selects_x11_lane requires xdpyinfo on PATH");
        return;
    }
    // xdotool is what `xtest_is_available()` shells to; without it the backend
    // cannot select the XTest input lane and the assertion would be testing the
    // host's missing tooling rather than the env recipe.
    if !command_available("xdotool") {
        eprintln!("skip: isolated_x11_env_recipe_selects_x11_lane requires xdotool on PATH");
        return;
    }

    // Restore the process env regardless of how this test exits. Capture before
    // we start the server so a startup failure still restores cleanly.
    let _env_restore = EnvRestore::capture(["DISPLAY", "XDG_SESSION_TYPE", "WAYLAND_DISPLAY"]);

    let mut server = HeadlessDisplay::start(provider, 90..=144);
    let display = server.name.clone();

    // Apply the spike's env recipe in-process. Per-process isolation under
    // nextest makes this safe; the EnvRestore guard undoes it on exit.
    set_var("DISPLAY", &display);
    set_var("XDG_SESSION_TYPE", "x11");
    remove_var("WAYLAND_DISPLAY");

    // `probe_environment` is async and side-effect free (it probes the
    // environment and portal versions; it does not open a capture session), so
    // a throwaway current-thread runtime is enough to drive it.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("building a tokio runtime for the probe should succeed");
    let environment = runtime
        .block_on(probe_environment())
        .expect("probe_environment should succeed against the throwaway X11 display");

    // Assert before relying on the guard's Drop; if any assertion fails the
    // guard still tears the display down during unwind.
    assert_eq!(
        environment.session_kind,
        SessionKind::X11,
        "XDG_SESSION_TYPE=x11 with DISPLAY={display} must select the X11 session lane even though \
         the /proc compositor scan still sees the host compositor (compositor={:?})",
        environment.compositor
    );
    assert_eq!(
        environment.capture_backend,
        CaptureBackendKind::X11,
        "the X11 session lane must select X11 capture"
    );
    assert_eq!(
        environment.input_backend,
        InputBackendKind::XTest,
        "the X11 session lane must select XTest input"
    );

    // Explicit teardown so success leaves no orphan server or lock; the guard's
    // Drop is the panic-path backstop.
    server.teardown();
}
