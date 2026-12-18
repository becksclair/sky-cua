//! CGEvent pointer and keyboard injection.
//!
//! Every function is synchronous and may sleep between events; callers run
//! them on a blocking thread. All points are global points with a top-left
//! origin (`DesktopLogical`).
//!
//! Event source and tap: events are created from a
//! `kCGEventSourceStateHIDSystemState` source and, on [`Route::HidTap`],
//! posted at `kCGHIDEventTap`, the point where hardware events enter the
//! window server. From there they take the same path as a physical device:
//! they move the visible cursor, update the global button and modifier state,
//! pass through every session-level event tap, and are routed to whatever
//! window is under the pointer or holds key focus. That routing is
//! independent of the posting process, which matters because the daemon is
//! never the active application and owns no windows. `kCGSessionEventTap`
//! enters after the HID-level state update, so it does not suit a
//! physical-input fallback. The HID-system state source matches the HID tap; a
//! private-state source would keep its own button and modifier bookkeeping
//! that diverges from what the window server sees. The source's local-event
//! suppression interval is set to zero so the user's own keyboard and mouse
//! are never suppressed after an injected event. Every event's flags are set
//! explicitly, so modifiers the user physically holds never leak into
//! injected clicks or keystrokes.
//!
//! [`Route::Process`] posts keyboard events with `CGEventPostToPid` instead.
//! They bypass window-server routing and arrive in one process's event queue,
//! so that process need not be the active application and the user's key
//! focus is untouched. The process hands them to the first responder of its
//! key window; see [`chord_reaches_inactive_application`] for the chords that
//! do not survive that path. Pointer events are never posted this way: a
//! process ignores a mouse event that is not addressed to one of its windows.
//! `window_events` builds window-addressed pointer events.

pub mod cross_drag;
pub mod layout;
mod plan;
#[cfg(test)]
mod sweep;
pub mod window_events;

use std::thread::sleep;
use std::time::Duration;

use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton, CGScrollEventUnit,
};
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};

use crate::effects::posting_event;
use crate::keymap;
use crate::permissions::{self, Permission};
use crate::types::MouseButton;

use plan::{KeyStroke, StrokeKind, TextSegment};

/// Pointer rest after moving onto a target before pressing, so hover-driven
/// controls (menus, toolbar buttons, web hover states) update first.
const HOVER_DWELL: Duration = Duration::from_millis(40);
/// Button hold between press and release of one click.
const CLICK_HOLD: Duration = Duration::from_millis(30);
/// Gap between the clicks of a multi-click; well inside the system
/// double-click interval (0.5 s by default).
const MULTI_CLICK_GAP: Duration = Duration::from_millis(40);
/// Hold after pressing before the first dragged event, and before releasing
/// after the last, so drag sources and drop targets register both ends.
const DRAG_EDGE_DWELL: Duration = Duration::from_millis(80);
/// Gap between interpolated dragged events.
const DRAG_STEP_GAP: Duration = Duration::from_millis(8);
/// Gap between scroll events.
const SCROLL_STEP_GAP: Duration = Duration::from_millis(8);
/// Gap between keyboard events, so applications that sample modifier state
/// asynchronously see each transition in order.
const KEY_EVENT_GAP: Duration = Duration::from_millis(4);

/// Only the offline nextest probe can vary a gap. Cross-app drag and
/// explicit waits never consult the sweep.
fn gap(_name: &'static str, normal: Duration) -> Duration {
    #[cfg(test)]
    if let Some(duration) = sweep::override_gap(_name) {
        return duration;
    }
    normal
}

/// Absolute ceiling, including JS turns with their own deadline. The
/// key gaps alone account for about 25 s at this limit.
const MAX_TEXT_KEY_EVENTS: usize = 6_250;
/// Ordinary typing took 20 to 33 ms per event in the guest. The
/// 45 s deadline still applies, including any editor readbacks.
const MAX_DESKTOP_TEXT_KEY_EVENTS: usize = 1_000;

pub fn move_pointer(x: f64, y: f64, interrupted: impl Fn() -> bool) -> Result<(), BackendError> {
    let poster = Poster::new(Route::HidTap)?;
    check_input(&interrupted)?;
    poster.mouse(CGEventType::MouseMoved, (x, y), CGMouseButton::Left, 0)
}

/// Check between complete press/release pairs. A cancelled operation may
/// already have delivered a prefix of the requested input.
fn check_input(cancelled: &impl Fn() -> bool) -> Result<(), BackendError> {
    if cancelled() {
        return Err(BackendError::new(
            BackendErrorCode::CuaActionOutcomeUnknown,
            "input interrupted during macOS dispatch",
        ));
    }
    Ok(())
}

/// Clicks `count` times (1 = single, 2 = double) at a point.
pub fn click(
    x: f64,
    y: f64,
    button: MouseButton,
    count: u32,
    cancelled: &impl Fn() -> bool,
) -> Result<(), BackendError> {
    if count == 0 {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "click count must be at least 1",
        ));
    }
    let poster = Poster::new(Route::HidTap)?;
    let (down, up, cg_button) = button_events(button);
    check_input(cancelled)?;
    poster.mouse(CGEventType::MouseMoved, (x, y), CGMouseButton::Left, 0)?;
    sleep(gap("hover", HOVER_DWELL));
    for click_state in 1..=i64::from(count) {
        if click_state > 1 {
            sleep(gap("between", MULTI_CLICK_GAP));
        }
        // The click-state field is what AppKit reports as `clickCount`; the
        // window server does not derive it for synthetic events.
        let release = poster.mouse_event(up, (x, y), cg_button, click_state)?;
        check_input(cancelled)?;
        poster.mouse(down, (x, y), cg_button, click_state)?;
        sleep(gap("hold", CLICK_HOLD));
        poster.post(&release);
    }
    Ok(())
}

type Point = (f64, f64);

/// Presses at `from`, moves through interpolated points, and releases at `to`.
pub fn drag(
    from: Point,
    to: Point,
    check_target: impl Fn(&[Point], Point) -> Result<(), BackendError>,
    cancelled: &impl Fn() -> bool,
) -> Result<(), BackendError> {
    let poster = Poster::new(Route::HidTap)?;
    post_drag(
        &poster,
        from,
        to,
        |path, travel| {
            check_target(path, travel)?;
            check_input(cancelled)
        },
        |event| poster.post(event),
        sleep,
    )
}

fn post_drag(
    poster: &Poster,
    from: Point,
    to: Point,
    check: impl Fn(&[Point], Point) -> Result<(), BackendError>,
    mut post: impl FnMut(&CGEvent),
    pause: impl Fn(Duration),
) -> Result<(), BackendError> {
    let make = |kind, at, clicks| poster.mouse_event(kind, at, CGMouseButton::Left, clicks);
    let up = |at| make(CGEventType::LeftMouseUp, at, 1);
    // Check the whole route in one window list before moving the pointer,
    // then again after hover has had a chance to open a panel.
    let mut path = plan::drag_path(from, to);
    path.insert(0, from);
    let moved = make(CGEventType::MouseMoved, from, 0)?;
    check(&path, (0., 0.))?;
    post(&moved);
    pause(gap("hover", HOVER_DWELL));
    let down = make(CGEventType::LeftMouseDown, from, 1)?;
    let mut release = up(from)?;
    check(&path, (0., 0.))?;
    post(&down);
    let dragged = (|| {
        pause(gap("edge", DRAG_EDGE_DWELL));
        let travel = |at: Point| (at.0 - from.0, at.1 - from.1);
        for (&last, &point) in path.iter().zip(&path[1..]) {
            let event = make(CGEventType::LeftMouseDragged, point, 1)?;
            let next_release = up(point)?;
            check(&[point], travel(last))?;
            post(&event);
            release = next_release;
            pause(gap("step", DRAG_STEP_GAP));
        }
        pause(gap("edge", DRAG_EDGE_DWELL));
        check(&[to], travel(to))
    })();
    // Even on target loss, release exactly once at the last posted point.
    // A partial gesture may already have changed the app. Never retry it.
    post(&release);
    dragged.map_err(|_| BackendError::new(
        BackendErrorCode::CuaActionOutcomeUnknown,
        "macOS drag interrupted after mouse-down. Release posted at the last point. Observe before further input.",
    ))
}

/// Current pointer in the same desktop points as a CGEvent location.
pub fn pointer_position() -> Result<(f64, f64), BackendError> {
    let event = CGEvent::new(None).ok_or_else(|| null_event("CGEventCreate"))?;
    let point = CGEvent::location(Some(&event));
    Ok((point.x, point.y))
}

/// Scrolls at an optional point, in wheel lines, using the CGEvent wheel
/// convention: positive `delta_y` moves the content down (the view scrolls
/// toward the top) and positive `delta_x` moves the content right (the view
/// scrolls toward the left).
pub fn scroll(
    at: Option<(f64, f64)>,
    delta_x: i32,
    delta_y: i32,
    cancelled: &impl Fn() -> bool,
) -> Result<(), BackendError> {
    let poster = Poster::new(Route::HidTap)?;
    if let Some(point) = at {
        poster.mouse(CGEventType::MouseMoved, point, CGMouseButton::Left, 0)?;
        sleep(gap("hover", HOVER_DWELL));
    }
    for (index, (wheel1, wheel2)) in plan::scroll_steps(delta_x, delta_y).into_iter().enumerate() {
        if index > 0 {
            sleep(gap("wheel", SCROLL_STEP_GAP));
        }
        check_input(cancelled)?;
        let event = poster.scroll_event(at, wheel1, wheel2)?;
        poster.post(&event);
    }
    Ok(())
}

/// Fails when typing `text` would post more key events than one request
/// may. Call before any input of the request is posted.
pub fn ensure_text_fits(text: &str, desktop_budget: bool) -> Result<(), BackendError> {
    let limit = if desktop_budget {
        MAX_DESKTOP_TEXT_KEY_EVENTS
    } else {
        MAX_TEXT_KEY_EVENTS
    };
    text_fits(plan::text_segments(text).len(), limit)
}

fn text_fits(key_events: usize, limit: usize) -> Result<(), BackendError> {
    if key_events > limit {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            format!(
                "the text needs {key_events} key events and one request may post {limit} (each line break, tab, and run of up to {} characters is one); send it in smaller parts",
                plan::MAX_UTF16_PER_EVENT
            ),
        ));
    }
    Ok(())
}

/// Where posted events enter the system; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The HID event tap: the events act on whatever is under the pointer or
    /// holds key focus, exactly as a physical device would.
    HidTap,
    /// The event queue of the process with this pid. Keyboard events only.
    Process(i32),
}

impl Route {
    /// The only way to post an event for an action, so that none is sent
    /// without being recorded first.
    fn send(self, event: &CGEvent) {
        posting_event();
        match self {
            Self::HidTap => CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event)),
            Self::Process(pid) => CGEvent::post_to_pid(pid, Some(event)),
        }
    }
}

/// Whether a chord posted on [`Route::Process`] takes effect in an
/// application that is not active.
///
/// An inactive application still hands key events to its first responder, so
/// text, navigation keys, and the Shift and Option chords a text view binds
/// itself all work. It does not match key events against its menus, so a
/// menu shortcut does nothing. Which chords are menu shortcuts depends on the
/// application; they hold Command almost always and Control sometimes, so a
/// chord holding either is treated as one.
pub fn chord_reaches_inactive_application(keys: &[String]) -> Result<bool, BackendError> {
    let modifiers = keymap::parse_chord(keys)?.modifiers;
    Ok(!modifiers.command && !modifiers.control)
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

pub fn check_keyboard() -> Result<(), BackendError> {
    keyboard_state(0)
}

fn keyboard_state(own: u64) -> Result<(), BackendError> {
    // An arrow's implicit Fn flag can outlive key-up. Only the Fn key
    // itself identifies a held modifier in that case.
    let flags = |state| {
        let flags = CGEventSource::flags_state(state).bits() & !plan::flag::SECONDARY_FN;
        if CGEventSource::key_state(state, keymap::vk::FUNCTION) {
            flags | plan::flag::SECONDARY_FN
        } else {
            flags
        }
    };
    let active = flags(CGEventSourceStateID::HIDSystemState)
        | flags(CGEventSourceStateID::CombinedSessionState);
    // SAFETY: read-only system query, no event listener or permission request.
    guard_keyboard(unsafe { IsSecureEventInputEnabled() != 0 }, active, own)
}

fn guard_keyboard(secure: bool, active: u64, own: u64) -> Result<(), BackendError> {
    use plan::flag::*;
    let modifiers = SHIFT | CONTROL | COMMAND | ALTERNATE | SECONDARY_FN;
    if secure || active & modifiers & !own != 0 {
        return Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "Secure input is active or a keyboard modifier is already held.",
        ));
    }
    Ok(())
}

fn plain_unicode(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{f700}'..='\u{f747}'))
}

/// Plan the same Unicode pairs as ordinary typing. A control character can
/// change the responder instead of inserting text, so reject the entire batch.
pub fn plain_segments(text: &str) -> Option<Vec<String>> {
    if !plain_unicode(text) {
        return None;
    }
    plan::text_segments(text)
        .into_iter()
        .map(|segment| match segment {
            TextSegment::Unicode(s) => String::from_utf16(&s).ok(),
            TextSegment::Key(_) => None,
        })
        .collect()
}

/// What must have happened before this keyboard event may be posted.
/// Inserted holds at most one event's worth of UTF-16. Never log the payload.
#[derive(Default)]
pub enum TextCheck {
    #[default]
    Recipient,
    PlainStart,
    /// After the last post: this many UTF-16 units follow the last proven
    /// state, with the caret after them.
    PlainEnd(usize),
    Start,
    /// The count and range of a field before Select All, even when it does
    /// not list its selections.
    Field,
    Replace,
    Inserted(Vec<u16>),
}

// Use the measured field's process queue from the first pair, never as
// a fallback. The foreground and recipient checks still run for each pair.
fn plain_route(route: Route, text: &str, target: Option<i32>) -> Route {
    match (route, target) {
        (Route::HidTap, Some(pid)) if pid > 0 && !text.is_empty() && plain_unicode(text) => {
            Route::Process(pid)
        }
        _ => route,
    }
}

/// Types text as Unicode key events, independent of the keyboard layout.
pub fn type_text(
    route: Route,
    text: &str,
    cancelled: &impl Fn() -> bool,
    recheck: impl Fn(TextCheck) -> Result<Option<i32>, BackendError>,
) -> Result<(), BackendError> {
    if text.is_empty() {
        return recheck(TextCheck::Recipient).map(drop);
    }
    type_segments(route, text, false, cancelled, recheck)
}

/// Types `text` over the selection that `TextCheck::Replace` must first
/// show, then confirms that the last segment arrived. Never resends.
pub fn replace_text(
    text: &str,
    cancelled: &impl Fn() -> bool,
    recheck: impl Fn(TextCheck) -> Result<Option<i32>, BackendError>,
) -> Result<(), BackendError> {
    if text.is_empty() {
        // Typing nothing would leave the old content selected.
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "an empty replacement must delete the selection instead",
        ));
    }
    type_segments(Route::HidTap, text, true, cancelled, recheck)
}

fn type_segments(
    route: Route,
    text: &str,
    replace: bool,
    cancelled: &impl Fn() -> bool,
    recheck: impl Fn(TextCheck) -> Result<Option<i32>, BackendError>,
) -> Result<(), BackendError> {
    let segments = plan::text_segments(text);
    text_fits(segments.len(), MAX_TEXT_KEY_EVENTS)?;
    let mut poster = Poster::new(route)?;
    post_segments(segments, replace, recheck, |segment, target| {
        // Only the initial check can select a target. Every pair after it
        // uses the same event source and the same destination.
        poster.route = plain_route(poster.route, text, target);
        let (key_code, units, implied) = match &segment {
            TextSegment::Unicode(units) => (0, Some(units.as_slice()), 0),
            TextSegment::Key(code) => (*code, None, plan::implied_key_flags(*code)),
        };
        let down = poster.key_event(key_code, true, implied, units)?;
        let up = poster.key_event(key_code, false, implied, units)?;
        check_keyboard()?;
        check_input(cancelled)?;
        poster.post(&down);
        poster.post(&up);
        Ok(())
    })
}

fn last_key_with_suffix(segments: &[TextSegment]) -> Option<usize> {
    segments[..segments.len().saturating_sub(1)]
        .iter()
        .rposition(|segment| matches!(segment, TextSegment::Key(_)))
}

pub fn requires_edit_proof(value: &str) -> bool {
    value.contains(['\n', '\r', '\t'])
        && last_key_with_suffix(&plan::text_segments(value)).is_some()
}

#[cfg(test)]
fn post_text_segments(
    segments: Vec<TextSegment>,
    recheck: impl Fn(TextCheck) -> Result<Option<i32>, BackendError>,
    post: impl FnMut(TextSegment, Option<i32>) -> Result<(), BackendError>,
) -> Result<(), BackendError> {
    post_segments(segments, false, recheck, post)
}

fn post_segments(
    segments: Vec<TextSegment>,
    replace: bool,
    recheck: impl Fn(TextCheck) -> Result<Option<i32>, BackendError>,
    mut post: impl FnMut(TextSegment, Option<i32>) -> Result<(), BackendError>,
) -> Result<(), BackendError> {
    // A queued Return or Tab can move focus after a successful focus check.
    // Prove the edits through the last such key with a suffix. Proving the
    // preceding chunks prevents a late prefix from standing in for the key.
    let boundary = last_key_with_suffix(&segments);
    let plain = segments.iter().try_fold(0, |count, segment| match segment {
        TextSegment::Unicode(units) => Some(count + units.len()),
        TextSegment::Key(_) => None,
    });
    // A replacement also counts what follows the last proven segment, so
    // its reply cannot come before its final segment. Return and Tab each
    // insert one unit.
    let end = if replace {
        let unproven = &segments[boundary.map_or(0, |last| last + 1)..];
        Some(
            unproven
                .iter()
                .map(|segment| match segment {
                    TextSegment::Unicode(units) => units.len(),
                    TextSegment::Key(_) => 1,
                })
                .sum(),
        )
    } else {
        plain
    };
    let mut check = if replace {
        TextCheck::Replace
    } else if plain.is_some() {
        TextCheck::PlainStart
    } else if boundary.is_some() {
        TextCheck::Start
    } else {
        TextCheck::Recipient
    };
    for (index, segment) in segments.into_iter().enumerate() {
        if index > 0 {
            sleep(gap("text", KEY_EVENT_GAP));
        }
        let next = if boundary.is_some_and(|last| index <= last) {
            TextCheck::Inserted(match &segment {
                TextSegment::Unicode(units) => units.clone(),
                TextSegment::Key(keymap::vk::RETURN) => vec![b'\n' as u16],
                TextSegment::Key(keymap::vk::TAB) => vec![b'\t' as u16],
                TextSegment::Key(_) => unreachable!("only Return and Tab split text"),
            })
        } else {
            TextCheck::Recipient
        };
        let choose_target = matches!(check, TextCheck::PlainStart);
        if let Err(error) =
            recheck(check).and_then(|pid| post(segment, if choose_target { pid } else { None }))
        {
            return Err(if index == 0 {
                error
            } else {
                BackendError::new(
                    BackendErrorCode::CuaActionOutcomeUnknown,
                    "macOS typing was interrupted after a partial write; observe again",
                )
            });
        }
        check = next;
    }
    // A successful post is not an edit. No more events may be sent from
    // this point, even when the editor has not moved at all.
    if let Some(units) = end {
        recheck(TextCheck::PlainEnd(units)).map_err(|_| {
            BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "The macOS text edit could not be confirmed. Observe again. Do not repeat.",
            )
        })?;
    }
    Ok(())
}

/// Presses one chord; see `keymap::parse_chord` for accepted key names.
pub fn press_keys_checked(
    route: Route,
    keys: &[String],
    cancelled: &impl Fn() -> bool,
    recheck: impl Fn() -> Result<(), BackendError>,
) -> Result<(), BackendError> {
    let parsed = keymap::parse_chord(keys)?;
    check_input(cancelled)?;
    // Pin the recipient across the main-thread layout query. For a plain
    // key (e.g. Backspace after Cmd+A), sample modifiers after the recipient
    // check below, so we don't mistake our just-posted release for a hold.
    if parsed.key.is_some()
        && (!parsed.modifiers.is_empty()
            || matches!(parsed.key, Some(keymap::KeyTarget::Layout(_))))
    {
        check_keyboard()?;
        recheck()?;
        check_input(cancelled)?;
    }
    let chord = layout::prepare(&parsed)?;
    let poster = Poster::new(route)?;
    // Allocate every release before posting the first press. Once posting
    // starts even cancellation cannot leave a modifier held.
    let events = plan::chord_plan(&chord)
        .iter()
        .map(|stroke| poster.stroke_event(stroke))
        .collect::<Result<Vec<_>, _>>()?;
    post_chord(
        &events,
        |index| {
            let own = if route == Route::HidTap && index > 0 {
                CGEvent::flags(Some(&events[index - 1])).bits()
            } else {
                0
            };
            check_input(cancelled)?;
            if (index > 0 || parsed != chord) && layout::prepare(&parsed)? != chord {
                return Err(BackendError::new(
                    BackendErrorCode::SnapshotStale,
                    "Keyboard layout changed",
                ));
            }
            // Metadata can wait on the main thread. Verify the recipient
            // after that wait, including while a modifier is held.
            check_input(cancelled)?;
            recheck()?;
            keyboard_state(own)?;
            check_input(cancelled)
        },
        |event| poster.post(event),
    )
}

// chord_plan nests each pair. The last n releases undo exactly the
// first n presses, even if cancellation arrives before the primary key.
fn post_chord<T>(
    events: &[T],
    check: impl Fn(usize) -> Result<(), BackendError>,
    mut post: impl FnMut(&T),
) -> Result<(), BackendError> {
    let mut held = 0;
    let presses = events[..events.len() / 2].iter().try_for_each(|event| {
        if held > 0 {
            sleep(gap("chord", KEY_EVENT_GAP));
        }
        check(held).map_err(|err| {
            if held == 0 {
                err
            } else {
                BackendError::new(
                    BackendErrorCode::CuaActionOutcomeUnknown,
                    "Keyboard dispatch interrupted after a press. Observe again.",
                )
            }
        })?;
        post(event);
        held += 1;
        Ok(())
    });
    for release in &events[events.len() - held..] {
        sleep(gap("chord", KEY_EVENT_GAP));
        post(release);
    }
    presses
}

/// An inactive text responder needs the flags on the key pair only. No
/// separate modifier transitions, no HID events and no gap during dispatch.
pub fn control_a(pid: i32) -> Result<impl FnOnce(), BackendError> {
    process_pair(pid, keymap::vk::ANSI_A, plan::flag::CONTROL, None)
}

/// Prepare both events before the caller's final recipient and cancellation checks.
pub fn process_pair(
    pid: i32,
    code: u16,
    flags: u64,
    units: Option<&[u16]>,
) -> Result<impl FnOnce() + use<>, BackendError> {
    let poster = Poster::new(Route::Process(pid))?;
    let key = |down| poster.key_event(code, down, flags, units);
    let down = key(true)?;
    let up = key(false)?;
    Ok(move || {
        poster.post(&down);
        poster.post(&up);
    })
}

fn button_events(button: MouseButton) -> (CGEventType, CGEventType, CGMouseButton) {
    match button {
        MouseButton::Left => (
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGMouseButton::Left,
        ),
        MouseButton::Right => (
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGMouseButton::Right,
        ),
    }
}

/// An event source configured for posting on one route; see the module docs.
struct Poster {
    source: CFRetained<CGEventSource>,
    route: Route,
}

impl Poster {
    /// Checks the event-synthesis grant and creates the event source.
    fn new(route: Route) -> Result<Self, BackendError> {
        if !permissions::status().post_event {
            return Err(permissions::missing_permission_error(Permission::PostEvent));
        }
        Self::unchecked(route)
    }

    /// Creates the event source without the permission check. Building events
    /// needs no grant; only posting does.
    fn unchecked(route: Route) -> Result<Self, BackendError> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .ok_or_else(|| null_event("CGEventSourceCreate"))?;
        CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
        Ok(Self { source, route })
    }

    fn post(&self, event: &CGEvent) {
        #[cfg(test)]
        sweep::posted(event);
        self.route.send(event);
    }

    fn mouse(
        &self,
        event_type: CGEventType,
        point: (f64, f64),
        button: CGMouseButton,
        click_state: i64,
    ) -> Result<(), BackendError> {
        let event = self.mouse_event(event_type, point, button, click_state)?;
        self.post(&event);
        Ok(())
    }

    fn mouse_event(
        &self,
        event_type: CGEventType,
        (x, y): (f64, f64),
        button: CGMouseButton,
        click_state: i64,
    ) -> Result<CFRetained<CGEvent>, BackendError> {
        let event =
            CGEvent::new_mouse_event(Some(&self.source), event_type, CGPoint { x, y }, button)
                .ok_or_else(|| null_event("CGEventCreateMouseEvent"))?;
        CGEvent::set_flags(Some(&event), CGEventFlags::empty());
        if click_state > 0 {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::MouseEventClickState,
                click_state,
            );
        }
        Ok(event)
    }

    fn scroll_event(
        &self,
        at: Option<(f64, f64)>,
        wheel1: i32,
        wheel2: i32,
    ) -> Result<CFRetained<CGEvent>, BackendError> {
        let event = CGEvent::new_scroll_wheel_event2(
            Some(&self.source),
            CGScrollEventUnit::Line,
            2,
            wheel1,
            wheel2,
            0,
        )
        .ok_or_else(|| null_event("CGEventCreateScrollWheelEvent2"))?;
        CGEvent::set_flags(Some(&event), CGEventFlags::empty());
        if let Some((x, y)) = at {
            CGEvent::set_location(Some(&event), CGPoint { x, y });
        }
        Ok(event)
    }

    /// A key event with explicit flags and an optional Unicode payload.
    fn key_event(
        &self,
        key_code: u16,
        down: bool,
        flags: u64,
        units: Option<&[u16]>,
    ) -> Result<CFRetained<CGEvent>, BackendError> {
        let event = CGEvent::new_keyboard_event(Some(&self.source), key_code, down)
            .ok_or_else(|| null_event("CGEventCreateKeyboardEvent"))?;
        CGEvent::set_flags(Some(&event), CGEventFlags::from_bits_retain(flags));
        if let Some(units) = units {
            debug_assert!(units.len() <= plan::MAX_UTF16_PER_EVENT);
            // SAFETY: `units` is a live slice and the length passed is its
            // length; CoreGraphics copies the string into the event.
            unsafe {
                CGEvent::keyboard_set_unicode_string(
                    Some(&event),
                    units.len() as _,
                    units.as_ptr(),
                );
            }
        }
        Ok(event)
    }

    fn stroke_event(&self, stroke: &KeyStroke) -> Result<CFRetained<CGEvent>, BackendError> {
        let mut buffer = [0u16; 2];
        let units = stroke.character.map(|ch| &*ch.encode_utf16(&mut buffer));
        let event = self.key_event(stroke.key_code, stroke.down, stroke.flags, units)?;
        if stroke.kind == StrokeKind::FlagsChanged {
            // Hardware reports modifier keys as flags-changed events, not key
            // downs; applications that watch modifiers listen for these.
            CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
        }
        Ok(event)
    }
}

fn null_event(function: &str) -> BackendError {
    BackendError::new(
        BackendErrorCode::Internal,
        format!("{function} returned null"),
    )
}

#[cfg(test)]
mod tests {
    //! These tests build CGEvents and read them back. They never post.

    use super::*;
    use crate::keymap::vk;

    #[test]
    fn interrupted_physical_drag_releases_only_at_the_last_posted_point() {
        let poster = Poster::unchecked(Route::HidTap).unwrap();
        let from = (30., 80.);
        let to = (210., 80.);
        let path = plan::drag_path(from, to);
        // Interrupt before hover, after each post and during the final dwell.
        for stop in 0..=path.len() + 3 {
            let mut events = Vec::new();
            let sent = std::cell::Cell::new(0_usize);
            let result = post_drag(
                &poster,
                from,
                to,
                |points, travel| {
                    if sent.get() < 2 {
                        assert_eq!(points[0], from);
                        assert_eq!(points[1..], path);
                        assert_eq!(travel, (0., 0.));
                    } else {
                        let last = sent.get().checked_sub(3).map_or(from, |index| path[index]);
                        assert_eq!(travel, (last.0 - from.0, last.1 - from.1));
                        assert_eq!(points.len(), 1);
                    }
                    check_input(&|| sent.get() == stop)
                },
                |event| {
                    let at = CGEvent::location(Some(event));
                    events.push((CGEvent::r#type(Some(event)), (at.x, at.y)));
                    sent.set(events.len());
                },
                |_| {},
            );
            if stop == 0 {
                assert!(events.is_empty());
                assert!(result.is_err());
                continue;
            }
            assert_eq!(events[0], (CGEventType::MouseMoved, from));
            if stop == 1 {
                assert_eq!(events.len(), 1);
            } else {
                let count = stop.min(path.len() + 2);
                assert_eq!(events.len(), count + 1);
                assert_eq!(events[1], (CGEventType::LeftMouseDown, from));
                assert_eq!(
                    events[count],
                    (CGEventType::LeftMouseUp, events[count - 1].1)
                );
                for (event, at) in events[2..count].iter().zip(&path) {
                    assert_eq!(*event, (CGEventType::LeftMouseDragged, *at));
                }
            }
            if stop <= path.len() + 2 {
                assert_eq!(result.unwrap_err().code, "CuaActionOutcomeUnknown");
            } else {
                result.unwrap();
            }
        }
    }

    #[test]
    fn secure_or_preexisting_modifiers_never_get_a_release() {
        use plan::flag::*;
        for active in [SHIFT, CONTROL, COMMAND, ALTERNATE, SECONDARY_FN] {
            assert!(guard_keyboard(false, active, 0).is_err());
            assert!(guard_keyboard(false, active, active).is_ok());
            assert!(guard_keyboard(true, active, active).is_err());
            let mut posted = Vec::new();
            assert!(
                post_chord(
                    &[1, 2],
                    |_| guard_keyboard(false, active, 0),
                    |e| posted.push(*e)
                )
                .is_err()
            );
            assert!(posted.is_empty());
        }
        let mut posted = Vec::new();
        let err = post_chord(
            &[1, 2, 3, 4],
            |held| guard_keyboard(held > 0, 0, 0),
            |e| posted.push(*e),
        )
        .unwrap_err();
        assert_eq!(err.code, "CuaActionOutcomeUnknown");
        assert_eq!(posted, [1, 4]);
    }

    #[test]
    fn cancelled_chord_releases_only_held_modifiers_once() {
        let chord = keymap::parse_chord(&["Cmd".into(), "Shift".into(), "A".into()]).unwrap();
        let events = plan::chord_plan(&chord);
        let mut posted = Vec::new();
        let count = std::cell::Cell::new(0);
        let result = post_chord(
            &events,
            |_| check_input(&|| count.get() == 2),
            |event| {
                posted.push((event.key_code, event.down));
                count.set(posted.len());
            },
        );
        assert_eq!(result.unwrap_err().code, "CuaActionOutcomeUnknown");
        let (first, second) = (events[0].key_code, events[1].key_code);
        assert_eq!(
            posted,
            [
                (first, true),
                (second, true),
                (second, false),
                (first, false)
            ]
        );
    }

    #[test]
    fn text_stops_if_return_changes_the_recipient() {
        let mut posted = Vec::new();
        let err = post_text_segments(
            plan::text_segments("\nprivate suffix"),
            |check| {
                if matches!(check, TextCheck::Start) {
                    return Ok(None);
                }
                Err(BackendError::new(
                    BackendErrorCode::SnapshotStale,
                    "sibling took focus",
                ))
            },
            |segment, _| {
                posted.push(segment);
                Ok(())
            },
        )
        .expect_err("must not type in the new key window");
        assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
        assert!(matches!(posted.as_slice(), [TextSegment::Key(_)]));
    }

    #[test]
    fn only_a_measured_foreground_insertion_uses_its_own_queue() {
        use Route::*;
        let text = "a".repeat(47);
        assert_eq!(plain_route(HidTap, &text, Some(7)), Process(7));
        assert_eq!(plain_route(HidTap, &text, None), HidTap);
        assert_eq!(plain_route(HidTap, &text, Some(0)), HidTap);
        assert_eq!(plain_route(HidTap, "", Some(7)), HidTap);
        assert_eq!(plain_route(Process(8), &text, Some(7)), Process(8));
        for control in ["\na", "send\n", "\t", "\u{2028}", "\u{f701}", "\x08"] {
            assert_eq!(plain_route(HidTap, control, Some(7)), HidTap);
        }
    }

    #[test]
    fn plain_readback_counts_utf16_units_once_after_all_chunks() {
        let chunks = plan::text_segments(&("a".repeat(19) + "🦀"));
        let sent = std::cell::Cell::new(0);
        let done = std::cell::Cell::new(false);
        post_text_segments(
            chunks,
            |check| {
                match (sent.get(), check) {
                    (0, TextCheck::PlainStart) | (1, TextCheck::Recipient) => (),
                    (2, TextCheck::PlainEnd(21)) => assert!(!done.replace(true)),
                    _ => panic!("unexpected editor check"),
                }
                Ok(Some(7))
            },
            |_, target| {
                assert_eq!(target, (sent.get() == 0).then_some(7));
                sent.set(sent.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert!(done.get());
    }

    #[test]
    fn plain_text_does_not_report_completion_or_retry_a_missing_edit() {
        let chunks = plan::text_segments(&"a".repeat(45));
        let sent = std::cell::Cell::new(0);
        let result = post_text_segments(
            chunks,
            |_| {
                if sent.get() == 3 {
                    return Err(BackendError::new(
                        BackendErrorCode::SnapshotStale,
                        "the focused editor did not change",
                    ));
                }
                Ok(None)
            },
            |_, _| {
                sent.set(sent.get() + 1);
                Ok(())
            },
        );
        assert_eq!(sent.get(), 3);
        assert_eq!(result.unwrap_err().code, "CuaActionOutcomeUnknown");
    }

    #[test]
    fn refuse_before_the_prefix_when_the_editor_cannot_prove_an_edit() {
        for value in ["hello\nworld", "hello\tworld", "\n\n"] {
            assert!(requires_edit_proof(value));
            let error = post_text_segments(
                plan::text_segments(value),
                |check| {
                    assert!(matches!(check, TextCheck::Start));
                    Err(BackendError::new(
                        BackendErrorCode::ActionUnsupportedForEnvironment,
                        "selection unavailable",
                    ))
                },
                |_, _| panic!("sent a prefix"),
            )
            .unwrap_err();
            assert_eq!(error.code, "ActionUnsupportedForEnvironment");
        }
        for value in ["", "hi", "hi\r\n", "a\t"] {
            assert!(!requires_edit_proof(value));
        }
    }

    #[test]
    fn typing_waits_for_the_edit_even_if_the_recipient_has_not_changed() {
        for text in ["\nsuffix", "\r\nsuffix", "\tsuffix", "🦀\nnext"] {
            let mut posted = Vec::new();
            let result = post_text_segments(
                plan::text_segments(text),
                |check| match check {
                    // The focused app still answers AX while Return is queued.
                    TextCheck::Inserted(units) if units == [10] || units == [9] => Err(
                        BackendError::new(BackendErrorCode::SnapshotStale, "no edit"),
                    ),
                    _ => Ok(None),
                },
                |segment, _| {
                    posted.push(segment);
                    Ok(())
                },
            );
            assert_eq!(result.unwrap_err().code, "CuaActionOutcomeUnknown");
            assert_eq!(posted.len(), 1 + usize::from(text.starts_with('🦀')));
            assert!(matches!(posted.last(), Some(TextSegment::Key(_))));
        }
    }

    #[test]
    fn a_delayed_prefix_cannot_count_as_the_line_break() {
        let steps = std::cell::RefCell::new(Vec::new());
        post_text_segments(
            plan::text_segments("🦀\r\nsecond\tmore"),
            |check| {
                steps.borrow_mut().push(match check {
                    TextCheck::Start => String::new(),
                    TextCheck::Inserted(units) => String::from_utf16(&units).unwrap(),
                    _ => panic!("missing edit check"),
                });
                Ok(Some(7))
            },
            |_, target| {
                assert_eq!(target, None);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(steps.into_inner(), ["", "🦀", "\n", "second", "\t"]);

        // No suffix to redirect, so a final Return requires only the
        // ordinary per-event recipient check.
        let posted = std::cell::Cell::new(0);
        post_text_segments(
            plan::text_segments("send\n"),
            |check| {
                assert!(matches!(check, TextCheck::Recipient));
                Ok(None)
            },
            |_, _| {
                posted.set(posted.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(posted.get(), 2);
    }

    #[test]
    fn text_rechecks_the_recipient_before_each_later_part() {
        let segments = plan::text_segments("first\tsecond\nthird");
        let steps = std::cell::RefCell::new(Vec::new());
        post_text_segments(
            segments.clone(),
            |_| {
                steps.borrow_mut().push(None);
                Ok(None)
            },
            |segment, _| {
                steps.borrow_mut().push(Some(segment));
                Ok(())
            },
        )
        .unwrap();
        let expected: Vec<_> = segments.into_iter().flat_map(|s| [None, Some(s)]).collect();
        assert_eq!(steps.into_inner(), expected);
    }

    fn replacement_checks(text: &str) -> (Result<(), BackendError>, Vec<String>, usize) {
        let steps = std::cell::RefCell::new(Vec::new());
        let posted = std::cell::Cell::new(0);
        let result = post_segments(
            plan::text_segments(text),
            true,
            |check| {
                steps.borrow_mut().push(match check {
                    TextCheck::Replace => "replace".into(),
                    TextCheck::Recipient => "recipient".into(),
                    TextCheck::Inserted(units) => String::from_utf16(&units).unwrap(),
                    TextCheck::PlainEnd(units) => format!("end {units}"),
                    _ => panic!("unexpected replacement check"),
                });
                Ok(Some(7))
            },
            |_, target| {
                // Replacement keys stay on the HID route with Select All.
                assert_eq!(target, None);
                posted.set(posted.get() + 1);
                Ok(())
            },
        );
        (result, steps.into_inner(), posted.get())
    }

    #[test]
    fn a_replacement_waits_for_select_all_and_confirms_its_last_segment() {
        // Plain text: one end check after every part, counted in UTF-16.
        let (result, steps, posted) = replacement_checks(&("a".repeat(19) + "🦀bc"));
        result.unwrap();
        assert_eq!(steps, ["replace", "recipient", "end 23"]);
        assert_eq!(posted, 2);

        // Multiline keeps proving each edit through the last line break and
        // then counts the final segment before reporting completion.
        let (result, steps, posted) = replacement_checks("one\ntwo");
        result.unwrap();
        assert_eq!(steps, ["replace", "one", "\n", "end 3"]);
        assert_eq!(posted, 3);
        let (result, steps, _) = replacement_checks("a\tb\r\nlast segment");
        result.unwrap();
        assert_eq!(steps, ["replace", "a", "\t", "b", "\n", "end 12"]);

        // A trailing line break has no suffix to prove but still counts.
        let (result, steps, _) = replacement_checks("send\n");
        result.unwrap();
        assert_eq!(steps, ["replace", "recipient", "end 5"]);
    }

    #[test]
    fn a_replacement_never_types_before_select_all_or_repeats_a_lost_end() {
        for text in ["plain", "one\ntwo"] {
            let posted = std::cell::Cell::new(0);
            let error = post_segments(
                plan::text_segments(text),
                true,
                |check| match check {
                    TextCheck::Replace => Err(BackendError::new(
                        BackendErrorCode::CuaActionOutcomeUnknown,
                        "select all did not settle",
                    )),
                    _ => panic!("checked past an unconfirmed Select All"),
                },
                |_, _| {
                    posted.set(posted.get() + 1);
                    Ok(())
                },
            )
            .unwrap_err();
            assert_eq!(error.message, "select all did not settle");
            assert_eq!(posted.get(), 0);
        }

        for text in ["plain words", "one\ntwo"] {
            let ends = std::cell::Cell::new(0);
            let posted = std::cell::Cell::new(0);
            let error = post_segments(
                plan::text_segments(text),
                true,
                |check| match check {
                    TextCheck::PlainEnd(_) => {
                        ends.set(ends.get() + 1);
                        Err(BackendError::new(
                            BackendErrorCode::SnapshotStale,
                            "the editor did not change",
                        ))
                    }
                    _ => Ok(None),
                },
                |_, _| {
                    posted.set(posted.get() + 1);
                    Ok(())
                },
            )
            .unwrap_err();
            assert_eq!(error.code, "CuaActionOutcomeUnknown");
            assert!(error.message.contains("Do not repeat"), "{}", error.message);
            assert_eq!(ends.get(), 1);
            assert_eq!(posted.get(), plan::text_segments(text).len());
        }
    }

    #[test]
    fn plan_flag_bits_match_coregraphics() {
        assert_eq!(plan::flag::SHIFT, CGEventFlags::MaskShift.bits());
        assert_eq!(plan::flag::CONTROL, CGEventFlags::MaskControl.bits());
        assert_eq!(plan::flag::ALTERNATE, CGEventFlags::MaskAlternate.bits());
        assert_eq!(plan::flag::COMMAND, CGEventFlags::MaskCommand.bits());
        assert_eq!(plan::flag::NUMERIC_PAD, CGEventFlags::MaskNumericPad.bits());
        assert_eq!(
            plan::flag::SECONDARY_FN,
            CGEventFlags::MaskSecondaryFn.bits()
        );
    }

    #[test]
    fn builds_mouse_events_with_click_state_and_location() {
        let poster = Poster::unchecked(Route::HidTap).unwrap();
        let event = poster
            .mouse_event(
                CGEventType::RightMouseDown,
                (123.5, 456.25),
                CGMouseButton::Right,
                2,
            )
            .unwrap();
        assert_eq!(CGEvent::r#type(Some(&event)), CGEventType::RightMouseDown);
        let location = CGEvent::location(Some(&event));
        assert_eq!((location.x, location.y), (123.5, 456.25));
        assert_eq!(
            CGEvent::integer_value_field(Some(&event), CGEventField::MouseEventClickState),
            2
        );
        assert_eq!(CGEvent::flags(Some(&event)), CGEventFlags::empty());
    }

    #[test]
    fn builds_unicode_key_events_with_the_full_payload() {
        let poster = Poster::unchecked(Route::HidTap).unwrap();
        let units: Vec<u16> = "héllo 😀 wörld!!".encode_utf16().collect();
        assert!(units.len() <= plan::MAX_UTF16_PER_EVENT);
        let event = poster.key_event(0, true, 0, Some(&units)).unwrap();
        let mut read = [0u16; 32];
        let mut length = 0;
        // SAFETY: both pointers reference live locals sized as declared.
        unsafe {
            CGEvent::keyboard_get_unicode_string(
                Some(&event),
                read.len() as _,
                &mut length,
                read.as_mut_ptr(),
            );
        }
        assert_eq!(&read[..length as usize], units.as_slice());
        assert_eq!(CGEvent::r#type(Some(&event)), CGEventType::KeyDown);
    }

    #[test]
    fn builds_chord_strokes_with_explicit_flags_and_types() {
        let poster = Poster::unchecked(Route::HidTap).unwrap();
        let keys = vec!["Ctrl".to_string(), "Shift".to_string(), "Tab".to_string()];
        let strokes = plan::chord_plan(&keymap::parse_chord(&keys).unwrap());
        let events: Vec<_> = strokes
            .iter()
            .map(|stroke| poster.stroke_event(stroke).unwrap())
            .collect();
        let summary: Vec<_> = events
            .iter()
            .map(|event| {
                (
                    CGEvent::r#type(Some(event)),
                    CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode),
                    CGEvent::flags(Some(event)),
                )
            })
            .collect();
        let control = CGEventFlags::MaskControl;
        let both = CGEventFlags::MaskControl | CGEventFlags::MaskShift;
        assert_eq!(
            summary,
            vec![
                (CGEventType::FlagsChanged, i64::from(vk::CONTROL), control),
                (CGEventType::FlagsChanged, i64::from(vk::SHIFT), both),
                (CGEventType::KeyDown, i64::from(vk::TAB), both),
                (CGEventType::KeyUp, i64::from(vk::TAB), both),
                (CGEventType::FlagsChanged, i64::from(vk::SHIFT), control),
                (
                    CGEventType::FlagsChanged,
                    i64::from(vk::CONTROL),
                    CGEventFlags::empty()
                ),
            ]
        );
    }

    #[test]
    fn builds_line_scroll_events() {
        let poster = Poster::unchecked(Route::HidTap).unwrap();
        let event = poster.scroll_event(Some((10.0, 20.0)), -3, 2).unwrap();
        assert_eq!(CGEvent::r#type(Some(&event)), CGEventType::ScrollWheel);
        assert_eq!(
            CGEvent::integer_value_field(Some(&event), CGEventField::ScrollWheelEventDeltaAxis1),
            -3
        );
        assert_eq!(
            CGEvent::integer_value_field(Some(&event), CGEventField::ScrollWheelEventDeltaAxis2),
            2
        );
        assert_eq!(
            CGEvent::integer_value_field(Some(&event), CGEventField::ScrollWheelEventIsContinuous),
            0
        );
    }

    #[test]
    fn zero_click_count_is_rejected_before_posting() {
        let error = click(0.0, 0.0, MouseButton::Left, 0, &|| false).unwrap_err();
        assert_eq!(error.code, "InvalidRequest");
    }

    #[test]
    fn invalid_chord_is_rejected_before_posting() {
        let error = press_keys_checked(
            Route::HidTap,
            &["Ctrl".to_string(), "Nope".to_string()],
            &|| false,
            || unreachable!(),
        )
        .unwrap_err();
        assert_eq!(error.code, "InvalidRequest");
    }

    #[test]
    fn menu_shortcut_chords_do_not_reach_an_inactive_application() {
        let reaches = |keys: &[&str]| {
            let keys: Vec<String> = keys.iter().map(ToString::to_string).collect();
            chord_reaches_inactive_application(&keys).unwrap()
        };
        for chord in [
            &["Return"][..],
            &["Shift", "Tab"],
            &["Alt", "Left"],
            &["Shift", "Alt", "Right"],
            &["F5"],
        ] {
            assert!(reaches(chord), "{chord:?}");
        }
        for chord in [
            &["Cmd", "A"][..],
            &["Cmd", "Shift", "Z"],
            &["Ctrl", "Tab"],
            &["Ctrl", "Alt", "Left"],
        ] {
            assert!(!reaches(chord), "{chord:?}");
        }
        let invalid = vec!["Shift".to_string(), "Nope".to_string()];
        assert_eq!(
            chord_reaches_inactive_application(&invalid)
                .unwrap_err()
                .code,
            "InvalidRequest"
        );
    }
}
