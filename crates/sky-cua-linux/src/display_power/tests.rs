use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use wayland_protocols_plasma::dpms::server::org_kde_kwin_dpms as kwin;
use wayland_protocols_plasma::dpms::server::org_kde_kwin_dpms_manager as kwin_manager;
use wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_manager_v1 as wlr_manager;
use wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_v1 as wlr;
use wayland_server::backend::{ClientData, ClientId, DisconnectReason, GlobalId};
use wayland_server::protocol::wl_output;
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
};

use super::*;

/// For a wait that must end by itself. Reaching it fails the test.
const PLENTY: Duration = Duration::from_secs(60);
/// For a wait that can only end by running out.
const A_MOMENT: Duration = Duration::from_millis(20);

/// What the compositor does with a request to turn an output on.
#[derive(Clone, Copy, PartialEq)]
enum Reaction {
    TurnsOn,
    Nothing,
    Unplugs,
    HangsUp,
    /// Only in the wlroots protocol.
    Fails,
}

/// A compositor with some outputs, each asleep or awake.
struct Compositor {
    asleep: Vec<bool>,
    /// The reaction of each output.
    reactions: Vec<Reaction>,
    outputs: Vec<GlobalId>,
    /// The value by which KWin calls an output asleep.
    kwin_mode: u32,
    requests: usize,
    hung_up: bool,
}

impl Compositor {
    fn with(asleep: &[bool]) -> Self {
        Self {
            asleep: asleep.to_vec(),
            reactions: vec![Reaction::TurnsOn; asleep.len()],
            outputs: Vec::new(),
            kwin_mode: 3,
            requests: 0,
            hung_up: false,
        }
    }

    fn that(mut self, reactions: &[Reaction]) -> Self {
        self.reactions = reactions.to_vec();
        self
    }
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
    mut compositor: Compositor,
    wake_timeout: Duration,
) -> (Result<bool, BackendError>, Compositor) {
    let (server, client) = UnixStream::pair().unwrap();
    let mut display = Display::<Compositor>::new().unwrap();
    let mut handle = display.handle();
    for index in 0..compositor.asleep.len() {
        let output = handle.create_global::<Compositor, wl_output::WlOutput, usize>(1, index);
        compositor.outputs.push(output);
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
    let line = server.try_clone().unwrap();
    handle.insert_client(server, Arc::new(ClientState)).unwrap();

    std::thread::scope(|scope| {
        let result = scope.spawn(|| {
            let connection = Connection::from_socket(client).unwrap();
            wake_outputs(&connection, PLENTY, wake_timeout)
        });
        while !result.is_finished() {
            display.dispatch_clients(&mut compositor).unwrap();
            display.flush_clients().unwrap();
            if compositor.hung_up {
                line.shutdown(Shutdown::Write).unwrap();
            }
            std::thread::yield_now();
        }
        // The last request may still wait in the socket.
        display.dispatch_clients(&mut compositor).unwrap();
        (result.join().unwrap(), compositor)
    })
}

#[test]
fn wakes_every_output_when_all_are_asleep() {
    for protocol in [Protocol::Kwin, Protocol::Wlr] {
        let (result, compositor) = wake(protocol, Compositor::with(&[true, true]), PLENTY);

        assert!(result.unwrap());
        assert_eq!(compositor.asleep, [false, false]);
        assert_eq!(compositor.requests, 2);
    }
}

#[test]
fn every_kwin_mode_but_on_is_asleep() {
    for kwin_mode in 1..=3 {
        let compositor = Compositor {
            kwin_mode,
            ..Compositor::with(&[true])
        };
        let (result, _) = wake(Protocol::Kwin, compositor, PLENTY);

        assert!(result.unwrap(), "mode {kwin_mode}");
    }
}

#[test]
fn leaves_an_output_off_while_another_is_on() {
    for protocol in [Protocol::Kwin, Protocol::Wlr] {
        let (result, compositor) = wake(protocol, Compositor::with(&[true, false]), PLENTY);

        assert!(!result.unwrap());
        assert_eq!(compositor.requests, 0);
    }
}

#[test]
fn one_output_that_comes_on_is_enough() {
    for protocol in [Protocol::Kwin, Protocol::Wlr] {
        let compositor =
            Compositor::with(&[true, true]).that(&[Reaction::TurnsOn, Reaction::HangsUp]);
        let (result, _) = wake(protocol, compositor, PLENTY);

        assert!(result.unwrap());
    }
}

#[test]
fn does_not_wait_for_an_output_that_went_away() {
    for (protocol, reaction) in [
        (Protocol::Kwin, Reaction::Unplugs),
        (Protocol::Wlr, Reaction::Unplugs),
        (Protocol::Wlr, Reaction::Fails),
    ] {
        let alone = Compositor::with(&[true]).that(&[reaction]);
        assert!(!wake(protocol, alone, PLENTY).0.unwrap());

        let with_another = Compositor::with(&[true, true]).that(&[reaction, Reaction::TurnsOn]);
        assert!(wake(protocol, with_another, PLENTY).0.unwrap());
    }
}

#[test]
fn reports_an_output_that_stays_asleep() {
    for protocol in [Protocol::Kwin, Protocol::Wlr] {
        let compositor = Compositor::with(&[true]).that(&[Reaction::Nothing]);
        let (result, compositor) = wake(protocol, compositor, A_MOMENT);

        assert_eq!(result.unwrap_err().code, "CaptureFrameBlank");
        assert_eq!(compositor.requests, 1);
    }
}

#[test]
fn only_a_session_that_names_x11_is_left_alone() {
    assert!(names_x11(Some("x11")));
    assert!(names_x11(Some("X11")));
    for other in [Some("wayland"), Some("tty"), None] {
        assert!(!names_x11(other), "{other:?}");
    }
}

#[test]
fn knows_nothing_without_a_power_protocol() {
    let (result, _) = wake(Protocol::Neither, Compositor::with(&[true]), PLENTY);

    assert!(!result.unwrap());
}

#[test]
fn gives_up_on_a_compositor_that_never_answers() {
    let (_server, client) = UnixStream::pair().unwrap();
    let connection = Connection::from_socket(client).unwrap();

    assert!(!wake_outputs(&connection, A_MOMENT, PLENTY).unwrap());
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
            power.mode(if compositor.asleep[index] {
                compositor.kwin_mode
            } else {
                0
            });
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
        display: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let kwin::Request::Set { mode } = request {
            assert_eq!(mode, 0);
            compositor.requests += 1;
            match compositor.reactions[*index] {
                Reaction::TurnsOn => {
                    compositor.asleep[*index] = false;
                    power.mode(0);
                    power.done();
                }
                Reaction::Unplugs => {
                    display.remove_global::<Self>(compositor.outputs[*index].clone());
                }
                Reaction::Nothing => {}
                Reaction::HangsUp => compositor.hung_up = true,
                Reaction::Fails => unreachable!("KWin has no such event"),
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
        display: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wlr::Request::SetMode { mode } = request {
            assert_eq!(mode.into_result().unwrap(), wlr::Mode::On);
            compositor.requests += 1;
            match compositor.reactions[*index] {
                Reaction::TurnsOn => {
                    compositor.asleep[*index] = false;
                    power.mode(wlr::Mode::On);
                }
                Reaction::Unplugs => {
                    display.remove_global::<Self>(compositor.outputs[*index].clone());
                }
                Reaction::Nothing => {}
                Reaction::HangsUp => compositor.hung_up = true,
                Reaction::Fails => power.failed(),
            }
        }
    }
}
