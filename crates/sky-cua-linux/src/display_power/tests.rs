use std::os::unix::net::UnixStream;
use std::sync::Arc;

use wayland_protocols_plasma::dpms::server::org_kde_kwin_dpms as kwin;
use wayland_protocols_plasma::dpms::server::org_kde_kwin_dpms_manager as kwin_manager;
use wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_manager_v1 as wlr_manager;
use wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_v1 as wlr;
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use wayland_server::protocol::wl_output;
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
};

use super::*;

/// For a wait that must end by itself. Reaching it fails the test.
const PLENTY: Duration = Duration::from_secs(60);

/// A compositor with some outputs, each asleep or awake.
#[derive(Default)]
struct Compositor {
    asleep: Vec<bool>,
    obeys: bool,
    requests: usize,
}

struct ClientState;

impl ClientData for ClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

#[derive(Clone, Copy)]
enum Protocol {
    Kwin,
    Wlr,
    Neither,
}

/// Runs `wake_outputs` against a compositor and returns what became of both.
fn wake(
    protocol: Protocol,
    asleep: &[bool],
    obeys: bool,
    wake_timeout: Duration,
) -> (Result<bool, BackendError>, Compositor) {
    let (server, client) = UnixStream::pair().unwrap();
    let mut display = Display::<Compositor>::new().unwrap();
    let mut handle = display.handle();
    for index in 0..asleep.len() {
        handle.create_global::<Compositor, wl_output::WlOutput, usize>(1, index);
    }
    match protocol {
        Protocol::Kwin => {
            handle.create_global::<Compositor, kwin_manager::OrgKdeKwinDpmsManager, ()>(1, ());
        }
        Protocol::Wlr => {
            handle.create_global::<Compositor, wlr_manager::ZwlrOutputPowerManagerV1, ()>(1, ());
        }
        Protocol::Neither => {}
    }
    handle.insert_client(server, Arc::new(ClientState)).unwrap();
    let mut compositor = Compositor {
        asleep: asleep.to_vec(),
        obeys,
        ..Default::default()
    };

    std::thread::scope(|scope| {
        let result = scope.spawn(|| {
            let connection = Connection::from_socket(client).unwrap();
            wake_outputs(&connection, PLENTY, wake_timeout)
        });
        while !result.is_finished() {
            display.dispatch_clients(&mut compositor).unwrap();
            display.flush_clients().unwrap();
            std::thread::yield_now();
        }
        // The last request may still wait in the socket.
        display.dispatch_clients(&mut compositor).unwrap();
        (result.join().unwrap(), compositor)
    })
}

#[test]
fn wakes_every_sleeping_output_and_leaves_the_others() {
    for protocol in [Protocol::Kwin, Protocol::Wlr] {
        let (result, compositor) = wake(protocol, &[true, false, true], true, PLENTY);

        assert!(result.unwrap());
        assert_eq!(compositor.asleep, [false, false, false]);
        assert_eq!(compositor.requests, 2);
    }
}

#[test]
fn sends_nothing_to_outputs_that_are_on() {
    for protocol in [Protocol::Kwin, Protocol::Wlr] {
        let (result, compositor) = wake(protocol, &[false, false], true, PLENTY);

        assert!(!result.unwrap());
        assert_eq!(compositor.requests, 0);
    }
}

#[test]
fn reports_an_output_that_stays_asleep() {
    for protocol in [Protocol::Kwin, Protocol::Wlr] {
        let (result, compositor) = wake(protocol, &[true], false, Duration::from_millis(20));

        assert_eq!(result.unwrap_err().code, "CaptureFrameBlank");
        assert_eq!(compositor.requests, 1);
    }
}

#[test]
fn knows_nothing_without_a_power_protocol() {
    let (result, _) = wake(Protocol::Neither, &[true], true, PLENTY);

    assert!(!result.unwrap());
}

#[test]
fn gives_up_on_a_compositor_that_never_answers() {
    let (_server, client) = UnixStream::pair().unwrap();
    let connection = Connection::from_socket(client).unwrap();

    assert!(!wake_outputs(&connection, Duration::from_millis(20), PLENTY).unwrap());
}

impl GlobalDispatch<wl_output::WlOutput, usize> for Compositor {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        output: New<wl_output::WlOutput>,
        index: &usize,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(output, *index);
    }
}

impl Dispatch<wl_output::WlOutput, usize> for Compositor {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_output::WlOutput,
        _: wl_output::Request,
        _: &usize,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<kwin_manager::OrgKdeKwinDpmsManager, ()> for Compositor {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        manager: New<kwin_manager::OrgKdeKwinDpmsManager>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(manager, ());
    }
}

impl Dispatch<kwin_manager::OrgKdeKwinDpmsManager, ()> for Compositor {
    fn request(
        compositor: &mut Self,
        _: &Client,
        _: &kwin_manager::OrgKdeKwinDpmsManager,
        request: kwin_manager::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let kwin_manager::Request::Get { id, output } = request {
            let index = *output.data::<usize>().unwrap();
            let power = init.init(id, index);
            power.supported(1);
            power.mode(if compositor.asleep[index] { 3 } else { 0 });
            power.done();
        }
    }
}

impl Dispatch<kwin::OrgKdeKwinDpms, usize> for Compositor {
    fn request(
        compositor: &mut Self,
        _: &Client,
        power: &kwin::OrgKdeKwinDpms,
        request: kwin::Request,
        index: &usize,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let kwin::Request::Set { mode } = request {
            assert_eq!(mode, 0);
            compositor.requests += 1;
            if compositor.obeys {
                compositor.asleep[*index] = false;
                power.mode(0);
                power.done();
            }
        }
    }
}

impl GlobalDispatch<wlr_manager::ZwlrOutputPowerManagerV1, ()> for Compositor {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        manager: New<wlr_manager::ZwlrOutputPowerManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(manager, ());
    }
}

impl Dispatch<wlr_manager::ZwlrOutputPowerManagerV1, ()> for Compositor {
    fn request(
        compositor: &mut Self,
        _: &Client,
        _: &wlr_manager::ZwlrOutputPowerManagerV1,
        request: wlr_manager::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wlr_manager::Request::GetOutputPower { id, output } = request {
            let index = *output.data::<usize>().unwrap();
            let power = init.init(id, index);
            power.mode(if compositor.asleep[index] {
                wlr::Mode::Off
            } else {
                wlr::Mode::On
            });
        }
    }
}

impl Dispatch<wlr::ZwlrOutputPowerV1, usize> for Compositor {
    fn request(
        compositor: &mut Self,
        _: &Client,
        power: &wlr::ZwlrOutputPowerV1,
        request: wlr::Request,
        index: &usize,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wlr::Request::SetMode { mode } = request {
            assert_eq!(mode.into_result().unwrap(), wlr::Mode::On);
            compositor.requests += 1;
            if compositor.obeys {
                compositor.asleep[*index] = false;
                power.mode(wlr::Mode::On);
            }
        }
    }
}
