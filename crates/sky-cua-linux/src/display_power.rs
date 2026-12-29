//! Wakes outputs that the compositor put to sleep (DPMS off).
//!
//! A sleeping output still answers a capture, but with an all-black picture.
//! KWin and the wlroots protocol family both tell whether an output is on and
//! turn it on again. On any other session nothing is known about the outputs,
//! so nothing is done.

use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use tokio::sync::Mutex;
use tokio::task::JoinError;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_callback, wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_plasma::dpms::client::org_kde_kwin_dpms::{self, OrgKdeKwinDpms};
use wayland_protocols_plasma::dpms::client::org_kde_kwin_dpms_manager::OrgKdeKwinDpmsManager;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::{
    self, ZwlrOutputPowerV1,
};

use crate::env_probe::non_empty_env;
use crate::session_presence::simulate_user_activity;

/// How long the compositor may take to tell the state of its outputs.
const STATE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long it may take to report every output on after the request.
const WAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the desktop may take to restart its idle timers.
const ACTIVITY_TIMEOUT: Duration = Duration::from_secs(2);

/// Turns the outputs on if all of them are asleep, and returns once the
/// compositor reports them on. While one is on, the others are off because
/// someone wants them off, so they stay that way. `Ok(false)` means there was
/// nothing to wake, or no way to know. An error means that every output is
/// asleep and stayed asleep.
pub(crate) async fn wake_displays() -> Result<bool, BackendError> {
    // `WAYLAND_DISPLAY` can be the owner's, inherited by work on an X11 display.
    if names_x11(non_empty_env("XDG_SESSION_TYPE").as_deref()) {
        return Ok(false);
    }

    // Requests that arrive together wake the outputs once. One that stops
    // waiting for its turn is gone.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::const_new(());
    let turn = ONE_AT_A_TIME.lock().await;

    // On its own task, so that a request that stops waiting now cannot leave the
    // outputs on without the idle timer that turns them off again.
    tokio::spawn(async move {
        let _turn = turn;
        let woke = tokio::task::spawn_blocking(wake_session_outputs)
            .await
            .map_err(check_failed)?;
        if !matches!(woke, Ok(false)) {
            restart_idle_timers().await;
        }
        woke
    })
    .await
    .map_err(check_failed)?
}

fn names_x11(session_type: Option<&str>) -> bool {
    session_type.is_some_and(|value| value.eq_ignore_ascii_case("x11"))
}

fn wake_session_outputs() -> Result<bool, BackendError> {
    match Connection::connect_to_env() {
        Ok(connection) => wake_outputs(&connection, STATE_TIMEOUT, WAKE_TIMEOUT),
        Err(error) => {
            tracing::debug!(%error, "no Wayland compositor to ask for its outputs");
            Ok(false)
        }
    }
}

/// The compositor's idle timer already fired. Without new activity it would
/// never fire again and the outputs would stay on for good.
async fn restart_idle_timers() {
    match tokio::time::timeout(ACTIVITY_TIMEOUT, simulate_user_activity()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::debug!(message = error.message, "idle timers were not restarted");
        }
        Err(_) => tracing::debug!("the desktop did not restart its idle timers in time"),
    }
}

fn check_failed(error: JoinError) -> BackendError {
    BackendError::new(
        BackendErrorCode::Internal,
        format!("the check for a sleeping display failed: {error}"),
    )
}

fn wake_outputs(
    connection: &Connection,
    state_timeout: Duration,
    wake_timeout: Duration,
) -> Result<bool, BackendError> {
    let deadline = Instant::now() + state_timeout;
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    let mut outputs = Outputs::default();

    // The first answer lists the globals, the second the state of each output.
    connection.display().get_registry(&handle, ());
    for pass in 1..=2 {
        if pass == 2 {
            outputs.watch(&handle);
        }
        connection.display().sync(&handle, pass);
        if let Err(error) = dispatch_until(&mut queue, &mut outputs, deadline, |outputs| {
            outputs.answered == pass
        }) {
            tracing::debug!(
                error,
                "the compositor did not tell the state of all its outputs"
            );
            break;
        }
    }

    // An output that has not told its state does not count as asleep.
    if !outputs.all_asleep() {
        return Ok(false);
    }
    outputs.turn_on();
    let deadline = Instant::now() + wake_timeout;
    if let Err(reason) = dispatch_until(&mut queue, &mut outputs, deadline, |outputs| {
        !outputs.any_asleep()
    }) && outputs.all_asleep()
    {
        return Err(still_asleep(reason));
    }
    // Nothing is left when every output went away or refused to be controlled.
    Ok(!outputs.found.is_empty())
}

fn still_asleep(reason: String) -> BackendError {
    BackendError::new(
        BackendErrorCode::CaptureFrameBlank,
        format!("the display is asleep and could not be turned on: {reason}"),
    )
}

/// Like `EventQueue::blocking_dispatch`, but gives up at `deadline`.
fn dispatch_until(
    queue: &mut EventQueue<Outputs>,
    outputs: &mut Outputs,
    deadline: Instant,
    is_done: impl Fn(&Outputs) -> bool,
) -> Result<(), String> {
    loop {
        queue
            .dispatch_pending(outputs)
            .map_err(|error| error.to_string())?;
        if is_done(outputs) {
            return Ok(());
        }
        queue.flush().map_err(|error| error.to_string())?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("the compositor did not answer in time".to_string());
        }
        let mut poll = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Rounded up, so that a last fraction of a millisecond does not spin.
        let wait = i32::try_from(remaining.as_millis() + 1).unwrap_or(i32::MAX);
        // SAFETY: `poll` points to one valid pollfd, whose descriptor `guard` keeps open.
        match unsafe { libc::poll(&raw mut poll, 1, wait) } {
            0 => {}
            1.. => match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
            },
            _ => {
                let error = std::io::Error::last_os_error();
                if error.kind() != ErrorKind::Interrupted {
                    return Err(error.to_string());
                }
            }
        }
    }
}

#[derive(Default)]
struct Outputs {
    found: Vec<Output>,
    kwin: Option<OrgKdeKwinDpmsManager>,
    wlr: Option<ZwlrOutputPowerManagerV1>,
    /// The last sync that the compositor answered.
    answered: u32,
}

struct Output {
    /// Its name in the registry.
    name: u32,
    output: wl_output::WlOutput,
    power: Option<Power>,
    is_asleep: bool,
}

enum Power {
    Kwin(OrgKdeKwinDpms),
    Wlr(ZwlrOutputPowerV1),
}

impl Outputs {
    fn watch(&mut self, handle: &QueueHandle<Self>) {
        for found in &mut self.found {
            found.power = if let Some(kwin) = &self.kwin {
                Some(Power::Kwin(kwin.get(&found.output, handle, found.name)))
            } else {
                self.wlr
                    .as_ref()
                    .map(|wlr| Power::Wlr(wlr.get_output_power(&found.output, handle, found.name)))
            };
        }
    }

    fn report(&mut self, name: u32, is_asleep: bool) {
        if let Some(output) = self.found.iter_mut().find(|output| output.name == name) {
            output.is_asleep = is_asleep;
        }
    }

    fn forget(&mut self, name: u32) {
        self.found.retain(|output| output.name != name);
    }

    fn all_asleep(&self) -> bool {
        !self.found.is_empty() && self.found.iter().all(|output| output.is_asleep)
    }

    fn any_asleep(&self) -> bool {
        self.found.iter().any(|output| output.is_asleep)
    }

    fn turn_on(&self) {
        for output in &self.found {
            match &output.power {
                Some(Power::Kwin(power)) => power.set(org_kde_kwin_dpms::Mode::On.into()),
                Some(Power::Wlr(power)) => power.set_mode(zwlr_output_power_v1::Mode::On),
                None => {}
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Outputs {
    fn event(
        outputs: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        let (name, interface) = match event {
            wl_registry::Event::Global {
                name, interface, ..
            } => (name, interface),
            wl_registry::Event::GlobalRemove { name } => return outputs.forget(name),
            _ => return,
        };
        if interface == wl_output::WlOutput::interface().name {
            outputs.found.push(Output {
                name,
                output: registry.bind(name, 1, handle, ()),
                power: None,
                is_asleep: false,
            });
        } else if interface == OrgKdeKwinDpmsManager::interface().name {
            outputs.kwin = Some(registry.bind(name, 1, handle, ()));
        } else if interface == ZwlrOutputPowerManagerV1::interface().name {
            outputs.wlr = Some(registry.bind(name, 1, handle, ()));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, u32> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        pass: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        outputs.answered = *pass;
    }
}

impl Dispatch<OrgKdeKwinDpms, u32> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &OrgKdeKwinDpms,
        event: org_kde_kwin_dpms::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // An output without DPMS support reports that it is on.
        if let org_kde_kwin_dpms::Event::Mode { mode } = event {
            outputs.report(*name, mode != u32::from(org_kde_kwin_dpms::Mode::On));
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, u32> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_power_v1::Event::Mode { mode } => {
                let is_asleep = mode == WEnum::Value(zwlr_output_power_v1::Mode::Off);
                outputs.report(*name, is_asleep);
            }
            // Its power can no longer be read or set.
            zwlr_output_power_v1::Event::Failed => outputs.forget(*name),
            _ => {}
        }
    }
}

delegate_noop!(Outputs: ignore wl_output::WlOutput);
delegate_noop!(Outputs: OrgKdeKwinDpmsManager);
delegate_noop!(Outputs: ZwlrOutputPowerManagerV1);

#[cfg(test)]
mod tests;
