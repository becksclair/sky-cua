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
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_callback, wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_plasma::dpms::client::org_kde_kwin_dpms::{self, OrgKdeKwinDpms};
use wayland_protocols_plasma::dpms::client::org_kde_kwin_dpms_manager::OrgKdeKwinDpmsManager;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::{
    self, ZwlrOutputPowerV1,
};

use crate::session_presence::simulate_user_activity;

/// How long the compositor may take to tell the state of its outputs.
const STATE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long it may take to report every output on after the request.
const WAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Turns sleeping outputs on and returns once the compositor reports them on.
/// `Ok(false)` means there was nothing to wake, or no way to know. An error
/// means that an output is asleep and stayed asleep.
pub(crate) async fn wake_displays() -> Result<bool, BackendError> {
    let woke = tokio::task::spawn_blocking(|| match Connection::connect_to_env() {
        Ok(connection) => wake_outputs(&connection, STATE_TIMEOUT, WAKE_TIMEOUT),
        Err(error) => {
            tracing::debug!(%error, "no Wayland compositor to ask for its outputs");
            Ok(false)
        }
    })
    .await
    .map_err(|error| {
        BackendError::new(
            BackendErrorCode::Internal,
            format!("the check for a sleeping display failed: {error}"),
        )
    })??;

    if woke {
        // The compositor's idle timer already fired. Without new activity it
        // would never fire again and the output would stay on for good.
        if let Err(error) = simulate_user_activity().await {
            tracing::debug!(message = error.message, "idle timers were not restarted");
        }
    }
    Ok(woke)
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
                "the compositor did not tell the state of its outputs"
            );
            return Ok(false);
        }
    }

    if !outputs.any_asleep() {
        return Ok(false);
    }
    outputs.turn_on();
    let deadline = Instant::now() + wake_timeout;
    dispatch_until(&mut queue, &mut outputs, deadline, |outputs| {
        !outputs.any_asleep()
    })
    .map_err(still_asleep)?;
    Ok(true)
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
        if unsafe { libc::poll(&raw mut poll, 1, wait) } > 0 {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.to_string()),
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
        for (index, found) in self.found.iter_mut().enumerate() {
            found.power = if let Some(kwin) = &self.kwin {
                Some(Power::Kwin(kwin.get(&found.output, handle, index)))
            } else {
                self.wlr
                    .as_ref()
                    .map(|wlr| Power::Wlr(wlr.get_output_power(&found.output, handle, index)))
            };
        }
    }

    fn any_asleep(&self) -> bool {
        self.found.iter().any(|output| output.is_asleep)
    }

    fn turn_on(&self) {
        for output in self.found.iter().filter(|output| output.is_asleep) {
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
        let wl_registry::Event::Global {
            name, interface, ..
        } = event
        else {
            return;
        };
        if interface == wl_output::WlOutput::interface().name {
            outputs.found.push(Output {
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

impl Dispatch<OrgKdeKwinDpms, usize> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &OrgKdeKwinDpms,
        event: org_kde_kwin_dpms::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // An output without DPMS support reports that it is on.
        if let org_kde_kwin_dpms::Event::Mode { mode } = event {
            outputs.found[*index].is_asleep = mode != u32::from(org_kde_kwin_dpms::Mode::On);
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, usize> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_output_power_v1::Event::Mode { mode } = event {
            outputs.found[*index].is_asleep = mode == WEnum::Value(zwlr_output_power_v1::Mode::Off);
        }
    }
}

delegate_noop!(Outputs: ignore wl_output::WlOutput);
delegate_noop!(Outputs: OrgKdeKwinDpmsManager);
delegate_noop!(Outputs: ZwlrOutputPowerManagerV1);

#[cfg(test)]
mod tests;
