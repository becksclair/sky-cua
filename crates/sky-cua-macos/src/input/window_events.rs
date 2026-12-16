//! Pointer events addressed to one window of an application that is not active.
//!
//! A mouse event posted to a process is ignored unless it names one of that
//! process's windows: the window number, the two "window under the pointer"
//! fields, and the event's location in that window's own coordinates. The
//! last of these has no public setter, so `CGEventSetWindowLocation` is
//! resolved at run time and the whole route reports itself unavailable when
//! the symbol is missing.
//!
//! For an inactive Chromium app, [`Activation::Chromium`] posts both notices
//! before mouse-down. Other AppKit applications need to believe they are
//! active and their window has to be key. [`Activation::Primed`]
//! sends the application an "activated" event, clicks outside the window's
//! content, which makes the window key, delivers the real click,
//! and then sends "deactivated". The receiving app can still raise a window
//! independently of activation. See the macOS desktop probe report.

mod gestures;

pub(crate) use gestures::{Gesture, GestureTarget};

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread::sleep;
use std::time::Duration;

use objc2::rc::Retained;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags};
use objc2_foundation::NSPoint;
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};

use super::{CLICK_HOLD, MULTI_CLICK_GAP};
use crate::permissions::{self, Permission};
use crate::windows;

/// `NSEventSubtypeApplicationActivated` and `...Deactivated`.
const APPLICATION_ACTIVATED: i16 = 1;
const APPLICATION_DEACTIVATED: i16 = 2;
/// Modifier flags the reference activation event carries with a window.
const ACTIVATION_FLAGS: usize = 0xC0000;
/// `NX_SUBTYPE_MOUSE_TOUCH`, the mouse subtype the reference events carry.
const MOUSE_SUBTYPE: i64 = 3;
/// Wait after the activation event before the first mouse event.
const ACTIVATION_SETTLE: Duration = Duration::from_millis(80);
/// How far above and left of the window the priming click lands. An event
/// that names the window makes it key wherever the click is, and out here no
/// view receives it. Accessibility cannot show that a point inside is inert.
const PRIMING_OFFSET: f64 = 40.0;
/// Wait after the priming click, so the window is key before the real click.
const PRIMING_SETTLE: Duration = Duration::from_millis(120);
/// Wait after the last click before the application is told it is inactive.
const DEACTIVATION_DELAY: Duration = Duration::from_millis(100);

/// The window a click is addressed to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowAddress {
    pub pid: i32,
    /// `CGWindowID`.
    pub window_id: u32,
    /// The window's top-left corner in desktop points.
    pub origin: (f64, f64),
}

/// What a window needs before a click posted to its process takes effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Activation {
    /// Balance the activation notices before the click so the window
    /// stays behind the foreground application. No priming click.
    Chromium,
    /// The application must believe it is active and the window must be key.
    Primed,
}

type SetWindowLocation = unsafe extern "C" fn(*const CGEvent, CGPoint);

fn set_window_location() -> Option<SetWindowLocation> {
    static SYMBOL: OnceLock<Option<SetWindowLocation>> = OnceLock::new();
    *SYMBOL.get_or_init(|| {
        // SAFETY: a NUL-terminated name looked up in the images already
        // loaded; a null result is handled.
        let symbol =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"CGEventSetWindowLocation".as_ptr()) };
        // SAFETY: the symbol is `void CGEventSetWindowLocation(CGEventRef,
        // CGPoint)` in every CoreGraphics that exports it.
        (!symbol.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut c_void, SetWindowLocation>(symbol) })
    })
}

/// Whether window-addressed events can be built on this system.
#[must_use]
pub fn is_available() -> bool {
    set_window_location().is_some()
}

fn pointer_delivery() -> Result<SetWindowLocation, BackendError> {
    if !permissions::status().post_event {
        return Err(permissions::missing_permission_error(Permission::PostEvent));
    }
    set_window_location().ok_or_else(|| {
        BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "CGEventSetWindowLocation is not available on this macOS version",
        )
    })
}

/// Left-clicks `count` times at a desktop point of `address`'s window
/// without making its application active. Blocks.
pub fn click(
    address: &WindowAddress,
    activation: Activation,
    at: (f64, f64),
    count: u32,
    cancelled: &impl Fn() -> bool,
    sent: &Cell<bool>,
) -> Result<(), BackendError> {
    let post = sender(sent);
    if count == 0 {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "click count must be at least 1",
        ));
    }
    let set_location = pointer_delivery()?;
    // The activation sequence is built before anything is posted, and each
    // click's pair before that click, so a failure never leaves the
    // application activated or a button held.
    objc2::rc::autoreleasepool(|_| {
        let mouse = |event_type, point, click_state| {
            mouse_event(address, event_type, point, click_state, set_location)
        };
        let click_pair = |point, click_state| -> Result<_, BackendError> {
            Ok((
                mouse(NSEventType::LeftMouseDown, point, click_state)?,
                mouse(NSEventType::LeftMouseUp, point, click_state)?,
            ))
        };
        super::check_input(cancelled)?;
        let mut hold = CLICK_HOLD;
        let primed = match activation {
            Activation::Chromium => {
                let inactive = prepare_chromium_click(address, windows::front_process_pid, post)?;
                hold = chromium_hold(count, inactive);
                None
            }
            Activation::Primed => {
                let (x, y) = address.origin;
                Some((
                    application_event(APPLICATION_ACTIVATED, address.window_id)?,
                    click_pair((x - PRIMING_OFFSET, y - PRIMING_OFFSET), 1)?,
                    application_event(APPLICATION_DEACTIVATED, 0)?,
                ))
            }
        };

        let pid = address.pid;
        let press = |(down, up), hold| {
            post(down, pid);
            sleep(hold);
            post(up, pid);
        };
        let deactivate = primed.map(|(activate, priming, deactivate)| {
            post(activate, pid);
            sleep(ACTIVATION_SETTLE);
            if !cancelled() {
                press(priming, CLICK_HOLD);
                sleep(PRIMING_SETTLE);
            }
            deactivate
        });
        let clicked = (1..=i64::from(count)).try_for_each(|click_state| {
            if click_state > 1 {
                sleep(super::gap("between", MULTI_CLICK_GAP));
            }
            super::check_input(cancelled)?;
            press(click_pair(at, click_state)?, super::gap("hold", hold));
            Ok(())
        });
        if let Some(deactivate) = deactivate {
            sleep(DEACTIVATION_DELAY);
            // An application the user brought forward meanwhile is really
            // active; telling it otherwise would take its key focus away.
            if windows::front_process_pid() != Some(pid) {
                post(deactivate, pid);
            }
        }
        clicked
    })
}

/// In Brave and Electron, a bare mouse-down can raise the window. Leaving
/// the application activated consumes that click instead. Name the window
/// in an activation notice, then end it *before* posting any mouse events.
/// These are posted to the app's queue, never to the session event tap.
fn prepare_chromium_click(
    address: &WindowAddress,
    mut front_pid: impl FnMut() -> Option<i32>,
    mut send: impl FnMut(Retained<CGEvent>, i32),
) -> Result<bool, BackendError> {
    let pid = address.pid;
    let activate = application_event(APPLICATION_ACTIVATED, address.window_id)?;
    let deactivate = application_event(APPLICATION_DEACTIVATED, 0)?;

    // A sibling of the user's active window can be the target. Leave the
    // real activation alone, including if focus changes during delivery.
    if let Some(front) = front_pid().filter(|&front| front != pid) {
        send(activate, pid);
        let current = front_pid();
        if current != Some(pid) {
            send(deactivate, pid);
            return Ok(current == Some(front));
        }
    }
    Ok(false)
}

// Only one click after both activation notices, with the same other app
// in front. Keep multi-click holds and the priming path independent.
fn chromium_hold(count: u32, inactive: bool) -> Duration {
    if inactive && count == 1 {
        Duration::from_millis(12)
    } else {
        CLICK_HOLD
    }
}

/// Track the first actual post, including an activation notice. A later
/// failure can still leave the app reacting to an event it received.
fn sender(sent: &Cell<bool>) -> impl Fn(Retained<CGEvent>, i32) + Copy {
    move |event, pid| {
        // SAFETY: plain call with a valid clock id.
        let now = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
        CGEvent::set_timestamp(Some(&event), now);
        #[cfg(test)]
        super::sweep::posted(&event);
        CGEvent::post_to_pid(pid, Some(&event));
        sent.set(true);
    }
}

unsafe extern "C" {
    /// Nanoseconds on `clock_id`, the unit of a CGEvent timestamp.
    fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
}

fn next_event_number() -> isize {
    static NEXT: AtomicIsize = AtomicIsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The AppKit-defined event an application receives when it becomes active
/// (naming the window that takes key focus) or stops being active.
fn application_event(subtype: i16, window_id: u32) -> Result<Retained<CGEvent>, BackendError> {
    let flags = if window_id == 0 { 0 } else { ACTIVATION_FLAGS };
    NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::AppKitDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags(flags),
        0.0,
        window_id as isize,
        None,
        subtype,
        0,
        0,
    )
    .and_then(|event| event.CGEvent())
    .ok_or_else(|| null_event("NSEvent otherEventWithType"))
}

fn mouse_event(
    address: &WindowAddress,
    event_type: NSEventType,
    (x, y): (f64, f64),
    click_state: i64,
    set_location: SetWindowLocation,
) -> Result<Retained<CGEvent>, BackendError> {
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        event_type,
        NSPoint::new(x, y),
        NSEventModifierFlags::empty(),
        0.0,
        address.window_id as isize,
        None,
        next_event_number(),
        click_state as isize,
        1.0,
    )
    .and_then(|event| event.CGEvent())
    .ok_or_else(|| null_event("NSEvent mouseEventWithType"))?;
    let window_id = i64::from(address.window_id);
    let set = |field, value| CGEvent::set_integer_value_field(Some(&event), field, value);
    CGEvent::set_flags(Some(&event), CGEventFlags::empty());
    CGEvent::set_location(Some(&event), CGPoint { x, y });
    let right = matches!(
        event_type,
        NSEventType::RightMouseDown | NSEventType::RightMouseUp
    );
    set(CGEventField::MouseEventButtonNumber, i64::from(right));
    set(CGEventField::MouseEventSubtype, MOUSE_SUBTYPE);
    set(CGEventField::MouseEventClickState, click_state);
    set(CGEventField::MouseEventWindowUnderMousePointer, window_id);
    set(
        CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
        window_id,
    );
    let local = CGPoint {
        x: x - address.origin.0,
        y: y - address.origin.1,
    };
    // SAFETY: `event` is a live CGEvent and the function only writes the
    // event's window-location field.
    unsafe { set_location(&raw const *event, local) };
    Ok(event)
}

fn null_event(function: &str) -> BackendError {
    BackendError::new(
        BackendErrorCode::Internal,
        format!("{function} returned no event"),
    )
}

#[cfg(test)]
mod tests {
    //! These tests build events and read them back. They never post.

    use objc2_core_graphics::CGEventType;

    use super::*;

    const ADDRESS: WindowAddress = WindowAddress {
        pid: 7,
        window_id: 4242,
        origin: (100.0, 50.0),
    };

    #[test]
    fn a_mouse_event_names_its_window_and_keeps_its_desktop_location() {
        let Some(set_location) = set_window_location() else {
            return;
        };
        let event = mouse_event(
            &ADDRESS,
            NSEventType::LeftMouseDown,
            (130.5, 70.25),
            2,
            set_location,
        )
        .unwrap();

        let field = |field| CGEvent::integer_value_field(Some(&event), field);
        assert_eq!(CGEvent::r#type(Some(&event)), CGEventType::LeftMouseDown);
        let location = CGEvent::location(Some(&event));
        assert_eq!((location.x, location.y), (130.5, 70.25));
        assert_eq!(field(CGEventField::MouseEventWindowUnderMousePointer), 4242);
        assert_eq!(
            field(CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent),
            4242
        );
        assert_eq!(field(CGEventField::MouseEventClickState), 2);
        assert_eq!(field(CGEventField::MouseEventSubtype), MOUSE_SUBTYPE);
        assert_eq!(CGEvent::flags(Some(&event)), CGEventFlags::empty());
    }

    #[test]
    fn application_events_are_appkit_defined() {
        for (subtype, window_id) in [(APPLICATION_ACTIVATED, 4242), (APPLICATION_DEACTIVATED, 0)] {
            let event = application_event(subtype, window_id).unwrap();
            // kCGEventType 13 is the AppKit-defined event class.
            assert_eq!(CGEvent::r#type(Some(&event)).0, 13);
        }
    }

    fn chromium_notices(front: &[Option<i32>], count: u32) -> (Vec<(i16, isize)>, Duration) {
        let mut current = front.iter().copied();
        let mut sent = Vec::new();
        let inactive = prepare_chromium_click(
            &ADDRESS,
            || current.next().unwrap(),
            |event, pid| {
                assert_eq!(pid, ADDRESS.pid);
                let notice = NSEvent::eventWithCGEvent(&event).unwrap();
                assert_eq!(notice.r#type(), NSEventType::AppKitDefined);
                sent.push((notice.subtype().0, notice.windowNumber()));
            },
        )
        .unwrap();
        (sent, chromium_hold(count, inactive))
    }

    #[test]
    fn chromium_preparation_balances_both_notices_without_a_priming_click() {
        let front = [Some(8), Some(8)];
        let (notices, hold) = chromium_notices(&front, 1);
        assert_eq!(
            notices,
            [(APPLICATION_ACTIVATED, 4242), (APPLICATION_DEACTIVATED, 0)]
        );
        assert_eq!(hold, Duration::from_millis(12));
        assert_eq!(chromium_notices(&front, 2).1, CLICK_HOLD);
        assert_eq!(chromium_notices(&[Some(8), Some(9)], 1).1, CLICK_HOLD);
        assert_eq!(chromium_notices(&[Some(8), None], 1).1, CLICK_HOLD);
    }

    #[test]
    fn chromium_preparation_leaves_real_activation_alone() {
        for front in [Some(ADDRESS.pid), None] {
            assert_eq!(chromium_notices(&[front], 1), (vec![], CLICK_HOLD));
        }
        assert_eq!(
            chromium_notices(&[Some(8), Some(ADDRESS.pid)], 1),
            (vec![(APPLICATION_ACTIVATED, 4242)], CLICK_HOLD)
        );
    }

    #[test]
    fn a_zero_click_count_is_rejected_before_anything_is_posted() {
        let sent = Cell::new(false);
        let error = click(
            &ADDRESS,
            Activation::Chromium,
            (0.0, 0.0),
            0,
            &|| false,
            &sent,
        )
        .unwrap_err();
        assert!(!sent.get());
        assert_eq!(error.code, "InvalidRequest");
    }
}
