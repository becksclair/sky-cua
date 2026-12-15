//! Single-window gestures for inactive Chromium applications.

use sky_cua_platform::model::RectF;
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};

use super::*;
use crate::input::{DRAG_EDGE_DWELL, DRAG_STEP_GAP, plan};
use crate::types::MacWindow;

type Point = (f64, f64);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Gesture {
    Secondary(Point),
    Drag { from: Point, to: Point },
}

impl Gesture {
    pub(crate) fn within(self, bounds: &RectF) -> bool {
        let inside = |(x, y): Point| {
            x >= bounds.x && x < bounds.right() && y >= bounds.y && y < bounds.bottom()
        };
        match self {
            Self::Secondary(at) => inside(at),
            Self::Drag { from, to } => inside(from) && inside(to),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GestureTarget {
    pub address: WindowAddress,
    gesture: Gesture,
    size: (f64, f64),
    process: ProcessGeneration,
}

impl GestureTarget {
    pub(crate) fn new(window: &MacWindow, gesture: Gesture) -> Result<Self, BackendError> {
        let bounds = &window.bounds;
        if !gesture.within(bounds) {
            return Err(BackendError::new(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "a background gesture must stay inside the addressed macOS window",
            ));
        }
        let process = process_generation(window.pid as u32).ok_or_else(stale)?;
        Ok(Self {
            address: WindowAddress {
                pid: window.pid,
                window_id: window.window_id,
                origin: (bounds.x, bounds.y),
            },
            gesture,
            size: (bounds.width, bounds.height),
            process,
        })
    }

    fn current(&self) -> bool {
        let WindowAddress {
            pid,
            window_id,
            origin: (x, y),
        } = self.address;
        windows::matches_gesture_window(pid, window_id, [x, y, self.size.0, self.size.1])
            && windows::front_process_pid().is_some_and(|pid| pid != self.address.pid)
    }

    pub(crate) fn post(
        &self,
        cancelled: impl Fn() -> bool,
        sent: &Cell<bool>,
    ) -> Result<(), BackendError> {
        let post = sender(sent);
        let set_location = pointer_delivery()?;
        let same_process = || process_generation(self.process.pid) == Some(self.process);
        let valid = || !cancelled() && self.current() && same_process();
        objc2::rc::autoreleasepool(|_| {
            if !valid() {
                return Err(stale());
            }
            prepare_chromium_click(&self.address, windows::front_process_pid, post)?;
            self.dispatch(set_location, valid, same_process, post, sleep)
        })
    }

    fn dispatch(
        &self,
        set_location: SetWindowLocation,
        valid: impl Fn() -> bool,
        same_process: impl Fn() -> bool,
        send: impl Fn(Retained<CGEvent>, i32),
        pause: impl Fn(Duration),
    ) -> Result<(), BackendError> {
        let gesture = self.gesture;
        let number = next_event_number() as i64;
        let make = |kind, at| {
            let event = mouse_event(&self.address, kind, at, 1, set_location)?;
            CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventNumber, number);
            if matches!(gesture, Gesture::Drag { .. }) {
                CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventSubtype, 0);
            }
            Ok::<_, BackendError>(event)
        };
        let pid = self.address.pid;
        let (start, down, up) = match gesture {
            Gesture::Secondary(at) => (at, NSEventType::RightMouseDown, NSEventType::RightMouseUp),
            Gesture::Drag { from, .. } => {
                (from, NSEventType::LeftMouseDown, NSEventType::LeftMouseUp)
            }
        };
        let down = make(down, start)?;
        let release = make(up, start)?;
        if !valid() {
            return Err(stale());
        }

        // Own a prebuilt up at the last posted point even when the next
        // allocation fails, the request goes away, or the window disappears.
        let mut held = Held {
            release: Some(release),
            send: |event| {
                if same_process() {
                    send(event, pid);
                    true
                } else {
                    false
                }
            },
        };
        send(down, pid);
        if let Gesture::Drag { from, to } = gesture {
            pause(DRAG_EDGE_DWELL);
            for point in plan::drag_path(from, to) {
                let dragged =
                    make(NSEventType::LeftMouseDragged, point).map_err(|_| interrupted())?;
                let release = make(up, point).map_err(|_| interrupted())?;
                if !valid() {
                    return Err(interrupted());
                }
                held.release = Some(release);
                send(dragged, pid);
                pause(DRAG_STEP_GAP);
            }
            pause(DRAG_EDGE_DWELL);
        } else {
            pause(CLICK_HOLD);
        }
        let current = valid();
        if !held.finish() || !current {
            return Err(interrupted());
        }
        Ok(())
    }
}

struct Held<F: Fn(Retained<CGEvent>) -> bool> {
    release: Option<Retained<CGEvent>>,
    send: F,
}

impl<F: Fn(Retained<CGEvent>) -> bool> Held<F> {
    fn finish(&mut self) -> bool {
        self.release.take().is_some_and(&self.send)
    }
}

impl<F: Fn(Retained<CGEvent>) -> bool> Drop for Held<F> {
    fn drop(&mut self) {
        self.finish();
    }
}

fn stale() -> BackendError {
    BackendError::new(
        BackendErrorCode::SnapshotStale,
        "gesture cancelled or the inactive macOS window changed before pointer input",
    )
}

fn interrupted() -> BackendError {
    BackendError::new(
        BackendErrorCode::CuaActionOutcomeUnknown,
        "macOS gesture interrupted after mouse-down. Release is best effort to the original process only. Observe before further input.",
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use objc2_core_graphics::CGEventType;

    use super::*;

    const START: Point = (120., 80.);
    const END: Point = (270., 90.);
    const DRAG: Gesture = Gesture::Drag {
        from: START,
        to: END,
    };

    unsafe extern "C" fn ignore_location(_: *const CGEvent, _: CGPoint) {}

    #[test]
    fn both_drag_endpoints_must_be_inside_the_same_surface() {
        let bounds = crate::coords::desktop_rect(120., 80., 151., 11.);
        assert!(DRAG.within(&bounds));
        for outside in [(119., 80.), (271., 80.), (120., 91.), (f64::NAN, 90.)] {
            assert!(!Gesture::Secondary(outside).within(&bounds));
            assert!(
                !Gesture::Drag {
                    from: START,
                    to: outside
                }
                .within(&bounds)
            );
            assert!(
                !Gesture::Drag {
                    from: outside,
                    to: END
                }
                .within(&bounds)
            );
        }
    }

    type Trace = Vec<(CGEventType, Point)>;

    // Invalidate the request after a given number of events. The original
    // process may still own the hold even if the window closed or moved.
    fn trace(gesture: Gesture, stop: usize, alive: bool) -> (Result<(), BackendError>, Trace) {
        let target = GestureTarget {
            address: WindowAddress {
                pid: 7,
                window_id: 4242,
                origin: (100., 50.),
            },
            gesture,
            size: (400., 300.),
            process: ProcessGeneration {
                pid: 7,
                started_at_micros: 42,
            },
        };
        let events = RefCell::new(Vec::new());
        let result = target.dispatch(
            set_window_location().unwrap_or(ignore_location),
            || events.borrow().len() < stop,
            || alive,
            |event, pid| {
                assert_eq!(pid, 7);
                let field = |key| CGEvent::integer_value_field(Some(&event), key);
                assert_eq!(field(CGEventField::MouseEventWindowUnderMousePointer), 4242);
                assert_eq!(
                    field(CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent),
                    4242
                );
                assert_eq!(
                    field(CGEventField::MouseEventButtonNumber),
                    i64::from(matches!(gesture, Gesture::Secondary(_)))
                );
                let point = CGEvent::location(Some(&event));
                events
                    .borrow_mut()
                    .push((CGEvent::r#type(Some(&event)), (point.x, point.y)));
            },
            |_| {},
        );
        (result, events.into_inner())
    }

    #[test]
    fn right_click_uses_the_requested_button_and_point() {
        let (result, click) = trace(Gesture::Secondary(END), usize::MAX, true);
        result.unwrap();
        assert_eq!(
            click,
            [
                (CGEventType::RightMouseDown, END),
                (CGEventType::RightMouseUp, END)
            ]
        );
    }

    #[test]
    fn drag_releases_once_at_the_last_posted_point_on_every_interruption() {
        let (result, full) = trace(DRAG, usize::MAX, true);
        result.unwrap();
        assert_eq!(full[0], (CGEventType::LeftMouseDown, START));
        assert_eq!(
            full[full.len() - 2..],
            [
                (CGEventType::LeftMouseDragged, END),
                (CGEventType::LeftMouseUp, END)
            ]
        );
        for stop in 1..full.len() {
            let (result, partial) = trace(DRAG, stop, true);
            assert_eq!(result.unwrap_err().code, "CuaActionOutcomeUnknown");
            assert_eq!(&partial[..stop], &full[..stop]);
            assert_eq!(
                partial[stop..],
                [(CGEventType::LeftMouseUp, full[stop - 1].1)]
            );
        }
        let (result, none) = trace(DRAG, 0, true);
        assert_eq!(result.unwrap_err().code, "SnapshotStale");
        assert!(none.is_empty());
    }

    #[test]
    fn never_release_into_a_recycled_process() {
        let (result, partial) = trace(DRAG, 1, false);
        assert_eq!(result.unwrap_err().code, "CuaActionOutcomeUnknown");
        assert_eq!(partial, [(CGEventType::LeftMouseDown, START)]);
    }
}
