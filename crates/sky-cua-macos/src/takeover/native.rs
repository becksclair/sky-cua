//! An opt-in, listen-only session tap on its own run loop. No event text,
//! window contents or user key history ever leave the callback.
use super::*;
use crate::keymap::vk;
use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopRunResult, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField as Field, CGEventFlags as Flags, CGEventSource as Source,
    CGEventSourceStateID as SourceId, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType as Kind, CGMouseButton, CGPreflightListenEventAccess,
    CGPreflightPostEventAccess,
};
use objc2_foundation::NSNotification;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::NonNull;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
    fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
}

const MONITOR_HEALTH_INTERVAL: Duration = Duration::from_millis(50);

const TYPES: &[Kind] = &[
    Kind::KeyDown,
    Kind::KeyUp,
    Kind::FlagsChanged,
    Kind::ScrollWheel,
    Kind::LeftMouseDown,
    Kind::RightMouseDown,
    Kind::OtherMouseDown,
    Kind::LeftMouseUp,
    Kind::RightMouseUp,
    Kind::OtherMouseUp,
    Kind::MouseMoved,
    Kind::LeftMouseDragged,
    Kind::RightMouseDragged,
    Kind::OtherMouseDragged,
    Kind::TabletPointer,
];

fn modifiers() -> Flags {
    Flags::MaskShift
        | Flags::MaskControl
        | Flags::MaskAlternate
        | Flags::MaskCommand
        | Flags::MaskSecondaryFn
}

fn availability() -> (bool, bool, bool) {
    // SAFETY: this Carbon query has no arguments or side effects.
    (
        CGPreflightListenEventAccess(),
        CGPreflightPostEventAccess(),
        unsafe { IsSecureEventInputEnabled() } != 0,
    )
}

fn available() -> Result<(), Refusal> {
    let (listen, post, secure) = availability();
    preflight(listen, post, secure)
}

fn preflight(listen: bool, post: bool, secure: bool) -> Result<(), Refusal> {
    if !listen || !post || secure {
        return Err(Refusal::MonitoringUnavailable);
    }
    Ok(())
}

pub(super) fn idle_input() -> Result<(), Refusal> {
    let source = SourceId::CombinedSessionState;
    if Source::flags_state(source).intersects(modifiers())
        || (0..32).any(|button| Source::button_state(source, CGMouseButton(button)))
    {
        return Err(Refusal::InputBusy);
    }
    Ok(())
}

pub(super) fn check_resume(control: &Control) -> Result<(), Refusal> {
    if control.lock().heartbeat.is_some() {
        let (listen, post, secure_input) = availability();
        let avail_ok = preflight(listen, post, secure_input).is_ok();
        let console_ok = autoreleasepool(|_| crate::console::active());
        if !avail_ok || !console_ok {
            control.interrupt(Reason::MonitorLost);
            tracing::warn!(
                listen,
                post,
                secure_input,
                console_active = console_ok,
                "takeover check_resume lost monitor"
            );
            return Err(Refusal::MonitoringUnavailable);
        }
        idle_input()?;
    }
    Ok(())
}

impl Session {
    /// Only call after explicit interactive sharing and control opt-in.
    /// The daemon must admit a single interactive session and serialize
    /// writes through cleanup. Keep that slot until stopped and idle.
    /// No permission prompts, automatic fallback, foreground or overlay work.
    /// `interrupted` runs on the monitor's threads and must return at once. It
    /// hears nothing until the monitor is ready. The error is `Activity` while
    /// input is held down, and `Escape` if that was pressed before this
    /// returned. Anything else is `Lost`.
    pub fn arm_interactive(interrupted: OnInterrupt) -> Result<Self, Interruption> {
        available()
            .and_then(|()| idle_input())
            .map_err(Refusal::interruption)?;
        Self::watched_by(interrupted, |control, ready| {
            autoreleasepool(|_| monitor(control, ready))
        })
    }
}

fn monitor(control: &Control, ready: mpsc::SyncSender<()>) -> Reason {
    let Some(run_loop) = CFRunLoop::current() else {
        return Reason::MonitorLost;
    };
    let mask = TYPES.iter().fold(0u64, |mask, kind| mask | (1 << kind.0));
    // SAFETY: the single run loop owns this source, and removes and invalidates
    // it before returning. The borrowed control lives on its caller's stack.
    let Some(port) = (unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            mask,
            Some(tap),
            std::ptr::from_ref(control).cast_mut().cast(),
        )
    }) else {
        return Reason::MonitorLost;
    };
    let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
        return Reason::MonitorLost;
    };
    // SAFETY: CoreFoundation's constant is valid for this run loop's lifetime.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let on_sleep = control.clone();
    let block = RcBlock::new(move |note: NonNull<NSNotification>| {
        on_sleep.interrupt(Reason::SessionInactive);
        // SAFETY: AppKit passes a valid notification for the block's duration.
        let name = unsafe { note.as_ref().name().to_string() };
        tracing::warn!(
            notification = %name,
            "takeover monitor received workspace session-inactive notification"
        );
    });
    // SAFETY: AppKit names and notification signature match. The block owns its
    // Control and is safe on the posting thread, including during removal.
    let observers = unsafe {
        [
            NSWorkspaceSessionDidResignActiveNotification,
            NSWorkspaceScreensDidSleepNotification,
            NSWorkspaceWillSleepNotification,
        ]
        .map(|name| {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
        })
    };
    enum MonitorExit {
        AlreadyStopped,
        TapInvalid {
            port_valid: bool,
            tap_enabled: bool,
        },
        Unavailable {
            listen: bool,
            post: bool,
            secure_input: bool,
        },
        ConsoleInactive {
            front_pid: Option<i32>,
        },
        HeartbeatExpired {
            age_ms: Option<u64>,
        },
        StartupFailed,
        RunLoopExited {
            result: CFRunLoopRunResult,
        },
    }

    let mut startup = Some(ready);
    let mut last_health_check: Option<Instant> = None;
    let (reason, exit) = loop {
        if matches!(control.phase(), Phase::Stopped(_)) {
            break (Reason::MonitorLost, MonitorExit::AlreadyStopped);
        }
        let port_valid = port.is_valid();
        let tap_enabled = port_valid && CGEvent::tap_is_enabled(&port);
        if !port_valid || !tap_enabled {
            break (
                Reason::MonitorLost,
                MonitorExit::TapInvalid {
                    port_valid,
                    tap_enabled,
                },
            );
        }
        let check_now = Instant::now();
        if last_health_check
            .is_none_or(|prev| check_now.duration_since(prev) >= MONITOR_HEALTH_INTERVAL)
        {
            let (listen, post, secure_input) = availability();
            if preflight(listen, post, secure_input).is_err() {
                break (
                    Reason::MonitorLost,
                    MonitorExit::Unavailable {
                        listen,
                        post,
                        secure_input,
                    },
                );
            }
            if !autoreleasepool(|_| crate::console::active()) {
                break (
                    Reason::SessionInactive,
                    MonitorExit::ConsoleInactive {
                        front_pid: crate::windows::front_process_pid(),
                    },
                );
            }
            last_health_check = Some(Instant::now());
        }
        let now = Instant::now();
        let expired_age_ms = {
            let mut state = control.lock();
            if state.expired(now) {
                Some(
                    state
                        .heartbeat
                        .map(|last| now.duration_since(last).as_millis() as u64),
                )
            } else {
                state.heartbeat = Some(now);
                None
            }
        };
        if let Some(age_ms) = expired_age_ms {
            break (
                Reason::MonitorLost,
                MonitorExit::HeartbeatExpired { age_ms },
            );
        }
        if let Some(tx) = startup.take()
            && (idle_input().is_err() || tx.send(()).is_err())
        {
            break (Reason::MonitorLost, MonitorExit::StartupFailed);
        }
        let result = autoreleasepool(|_| CFRunLoop::run_in_mode(mode, 0.01, false));
        if matches!(
            result,
            CFRunLoopRunResult::Finished | CFRunLoopRunResult::Stopped
        ) {
            break (Reason::MonitorLost, MonitorExit::RunLoopExited { result });
        }
    };
    control.interrupt(reason);
    run_loop.remove_source(Some(&source), mode);
    port.invalidate();
    for observer in observers {
        // SAFETY: the token came from this notification center.
        unsafe { center.removeObserver((*observer).as_ref()) };
    }
    match exit {
        MonitorExit::AlreadyStopped => {}
        MonitorExit::TapInvalid {
            port_valid,
            tap_enabled,
        } => {
            tracing::warn!(
                port_valid,
                tap_enabled,
                "takeover monitor loop detected invalid or disabled CGEventTap"
            );
        }
        MonitorExit::Unavailable {
            listen,
            post,
            secure_input,
        } => {
            tracing::warn!(
                listen,
                post,
                secure_input,
                "takeover monitor loop lost input monitoring availability"
            );
        }
        MonitorExit::ConsoleInactive { front_pid } => {
            tracing::warn!(
                ?front_pid,
                "takeover monitor loop detected inactive console"
            );
        }
        MonitorExit::HeartbeatExpired { age_ms } => {
            tracing::warn!(
                heartbeat_age_ms = ?age_ms,
                timeout_ms = MONITOR_TIMEOUT.as_millis() as u64,
                "takeover monitor loop heartbeat expired"
            );
        }
        MonitorExit::StartupFailed => {
            tracing::warn!("takeover monitor startup handshake failed");
        }
        MonitorExit::RunLoopExited { result } => {
            tracing::warn!(?result, "takeover monitor CFRunLoop exited unexpectedly");
        }
    }
    reason
}

fn field(event: &CGEvent, id: Field) -> i64 {
    CGEvent::integer_value_field(Some(event), id)
}

unsafe extern "C-unwind" fn tap(
    _: CGEventTapProxy,
    kind: Kind,
    event: NonNull<CGEvent>,
    context: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: see monitor. The event is borrowed only during this callback.
    let control = unsafe { &*context.cast::<Control>() };
    if matches!(
        kind,
        Kind::TapDisabledByTimeout | Kind::TapDisabledByUserInput
    ) {
        control.interrupt(Reason::MonitorLost);
        tracing::warn!(?kind, "takeover CGEventTap disabled by macOS");
    } else {
        activity(control, kind, unsafe { event.as_ref() });
    }
    event.as_ptr()
}

fn activity(control: &Control, kind: Kind, event: &CGEvent) {
    if field(event, Field::EventSourceUnixProcessID) == i64::from(std::process::id())
        && control
            .0
            .echoes
            .lock()
            .unwrap()
            .consume(kind, event, Instant::now())
    {
        return;
    }
    // A single Escape stops immediately. Other keys, including accessibility
    // shortcuts, pass through untouched and pause on their first transition.
    if kind == Kind::KeyDown && field(event, Field::KeyboardEventKeycode) == i64::from(vk::ESCAPE) {
        control.interrupt(Reason::Escape);
    } else if kind != Kind::MouseMoved
        || field(event, Field::MouseEventDeltaX) != 0
        || field(event, Field::MouseEventDeltaY) != 0
    {
        control.interrupt(Reason::Activity);
    }
}

#[derive(Default)]
pub(super) struct Echoes {
    serial: i64,
    pending: VecDeque<(i64, Kind, u64, Instant)>,
}

impl Echoes {
    fn mark(&mut self, event: &CGEvent, now: Instant) {
        // WindowServer assigns zero timestamps on receipt. Stamp every
        // primitive at posting, including a preallocated, delayed release.
        // SAFETY: CLOCK_UPTIME_RAW returns CGEvent uptime in nanoseconds.
        let timestamp = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
        CGEvent::set_timestamp(Some(event), timestamp);
        self.serial += 1;
        CGEvent::set_integer_value_field(Some(event), Field::EventSourceUserData, self.serial);
        if self.pending.len() == 64 {
            self.pending.pop_front();
        }
        self.pending
            .push_back((self.serial, CGEvent::r#type(Some(event)), timestamp, now));
    }

    fn consume(&mut self, kind: Kind, event: &CGEvent, now: Instant) -> bool {
        let tag = field(event, Field::EventSourceUserData);
        let timestamp = CGEvent::timestamp(Some(event));
        let index = self.pending.iter().position(|&(id, ty, time, sent)| {
            id == tag
                && ty == kind
                && time == timestamp
                && now.duration_since(sent) < Duration::from_millis(250)
        });
        index.and_then(|i| self.pending.remove(i)).is_some()
    }
}

// Only a private CGEventCreateCopy is transferred, never the caller's
// mutable event. It is consumed exclusively by the cleanup thread.
struct OwnedUp(CFRetained<CGEvent>);
// SAFETY: a uniquely owned Core Graphics event has no thread affinity.
// No references to this copy escape before transfer.
unsafe impl Send for OwnedUp {}

impl OwnedUp {
    fn post(self, control: &Control) {
        control.post(&self.0);
    }
}

impl Control {
    fn post(&self, event: &CGEvent) {
        self.0.echoes.lock().unwrap().mark(event, Instant::now());
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
    }
}

impl Epoch {
    /// Use for prepared foreground HID pairs only. The caller must retain
    /// existing recipient, permission and input-source checks and pacing.
    pub fn post_pair(&self, down: &CGEvent, up: &CGEvent) -> Result<Held, Refusal> {
        // A posted up may not yet be reflected in the shared key state.
        // Give a stale epoch precedence and recheck when reserving the post.
        self.check_authority(&self.control.lock())?;
        let source = SourceId::CombinedSessionState;
        let busy = match (CGEvent::r#type(Some(down)), CGEvent::r#type(Some(up))) {
            (Kind::LeftMouseDown, Kind::LeftMouseUp) => {
                Source::button_state(source, CGMouseButton::Left)
            }
            (Kind::RightMouseDown, Kind::RightMouseUp) => {
                Source::button_state(source, CGMouseButton::Right)
            }
            (Kind::KeyDown, Kind::KeyUp) | (Kind::FlagsChanged, Kind::FlagsChanged) => {
                let code = field(down, Field::KeyboardEventKeycode);
                if code != field(up, Field::KeyboardEventKeycode) {
                    return Err(Refusal::InvalidEvent);
                }
                let code = u16::try_from(code).map_err(|_| Refusal::InvalidEvent)?;
                let modifier = match code {
                    vk::SHIFT | vk::RIGHT_SHIFT => Flags::MaskShift,
                    vk::COMMAND | vk::RIGHT_COMMAND => Flags::MaskCommand,
                    vk::OPTION | vk::RIGHT_OPTION => Flags::MaskAlternate,
                    vk::CONTROL | vk::RIGHT_CONTROL => Flags::MaskControl,
                    vk::FUNCTION => Flags::MaskSecondaryFn,
                    _ => Flags::empty(),
                };
                if CGEvent::r#type(Some(down)) == Kind::FlagsChanged {
                    let before = CGEvent::flags(Some(up)) & modifiers();
                    let after = CGEvent::flags(Some(down)) & modifiers();
                    if modifier.is_empty()
                        || before.intersects(modifier)
                        || after != before | modifier
                    {
                        return Err(Refusal::InvalidEvent);
                    }
                    if Source::flags_state(source).intersects(modifier) {
                        return Err(Refusal::InputBusy);
                    }
                } else if !modifier.is_empty() {
                    return Err(Refusal::InvalidEvent);
                }
                Source::key_state(source, code)
            }
            _ => return Err(Refusal::InvalidEvent),
        };
        if busy {
            return Err(Refusal::InputBusy);
        }
        let release = OwnedUp(CGEvent::new_copy(Some(up)).ok_or(Refusal::InvalidEvent)?);
        let control = self.control.clone();
        self.press(|| self.control.post(down), move || release.post(&control))
    }

    pub fn post_motion(&self, event: &CGEvent) -> Result<(), Refusal> {
        if !matches!(
            CGEvent::r#type(Some(event)),
            Kind::MouseMoved | Kind::ScrollWheel
        ) {
            return Err(Refusal::InvalidEvent);
        }
        self.dispatch(|| self.control.post(event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_or_suspended_input_is_unavailable() {
        for (listen, post, secure) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            assert_eq!(
                preflight(listen, post, secure),
                Err(Refusal::MonitoringUnavailable)
            );
        }
        assert_eq!(preflight(true, true, false), Ok(()));
    }

    #[test]
    fn echoes_are_bounded_exact_and_one_use() {
        let now = Instant::now();
        let event = CGEvent::new_keyboard_event(None, vk::ANSI_A, true).unwrap();
        let mut echoes = Echoes::default();
        echoes.mark(&event, now);
        let timestamp = CGEvent::timestamp(Some(&event));
        assert_ne!(timestamp, 0, "WindowServer replaces zero timestamps");
        CGEvent::set_timestamp(Some(&event), timestamp + 1);
        assert!(!echoes.consume(Kind::KeyDown, &event, now));
        CGEvent::set_timestamp(Some(&event), timestamp);
        assert!(!echoes.consume(Kind::KeyUp, &event, now));
        assert!(echoes.consume(Kind::KeyDown, &event, now));
        assert!(!echoes.consume(Kind::KeyDown, &event, now));
        for _ in 0..100 {
            echoes.mark(&event, now);
        }
        assert_eq!(echoes.pending.len(), 64);
        assert!(!echoes.consume(Kind::KeyDown, &event, now + Duration::from_millis(250)));
    }

    #[test]
    fn interrupted_pairs_are_refused_before_input_validation() {
        let session = Session::start().unwrap();
        let stale = session.epoch().unwrap();
        let event = CGEvent::new_keyboard_event(None, vk::ANSI_A, true).unwrap();
        session.control().pause();
        session.resume_after_user_request(|| Some(())).unwrap();
        assert!(matches!(
            stale.post_pair(&event, &event),
            Err(Refusal::Interrupted)
        ));
    }

    #[test]
    fn simultaneous_input_pauses_and_escape_stops_without_consuming_the_key() {
        let session = Session::start().unwrap();
        let control = session.control();
        let event = CGEvent::new_keyboard_event(None, vk::ESCAPE, true).unwrap();
        CGEvent::set_integer_value_field(
            Some(&event),
            Field::EventSourceUnixProcessID,
            i64::from(std::process::id()),
        );
        control
            .0
            .echoes
            .lock()
            .unwrap()
            .mark(&event, Instant::now());
        activity(&control, Kind::KeyDown, &event);
        assert_eq!(control.phase(), Phase::Armed);
        for kind in [
            Kind::LeftMouseDown,
            Kind::ScrollWheel,
            Kind::FlagsChanged,
            Kind::KeyUp,
        ] {
            activity(&control, kind, &event);
            assert_eq!(control.phase(), Phase::Paused(Reason::Activity));
            session.resume_after_user_request(|| Some(())).unwrap();
        }
        let motion = CGEvent::new_mouse_event(
            None,
            Kind::MouseMoved,
            objc2_core_foundation::CGPoint { x: 10., y: 20. },
            CGMouseButton::Left,
        )
        .unwrap();
        activity(&control, Kind::MouseMoved, &motion);
        assert_eq!(control.phase(), Phase::Armed);
        CGEvent::set_integer_value_field(Some(&motion), Field::MouseEventDeltaX, 2);
        activity(&control, Kind::MouseMoved, &motion);
        assert_eq!(control.phase(), Phase::Paused(Reason::Activity));
        activity(&control, Kind::KeyDown, &event);
        assert_eq!(control.phase(), Phase::Stopped(Reason::Escape));
        assert_eq!(
            field(&event, Field::KeyboardEventKeycode),
            i64::from(vk::ESCAPE)
        );
    }
}
