//! A normal mouse-up can commit a drop. On interruption cancel the native
//! tracking loop first, then release away from the receiver and any new cover.
use super::*;
use crate::windows::cross_drag::Route as DragRoute;
use sky_cua_platform::process::darwin::process_generation;

pub(crate) fn post(
    route: &DragRoute,
    check: impl Fn(bool) -> Result<(), BackendError>,
    hover: impl FnOnce() -> Result<(), BackendError>,
) -> Result<(), BackendError> {
    let pointer_at = |point: Point| {
        pointer_position()
            .is_ok_and(|at| (at.0 - point.0).abs() < 1. && (at.1 - point.1).abs() < 1.)
    };
    let poster = Poster::new(Route::HidTap)?;
    let mouse = |kind, point| poster.mouse_event(kind, point, CGMouseButton::Left, 1);
    let cancel_down = poster.key_event(keymap::vk::ESCAPE, true, 0, None)?;
    let cancel_up = poster.key_event(keymap::vk::ESCAPE, false, 0, None)?;
    let release = mouse(CGEventType::LeftMouseUp, route.to)?;
    let press = mouse(CGEventType::LeftMouseDown, route.from)?;
    let path = plan::drag_path(route.from, route.to)
        .into_iter()
        .map(|point| mouse(CGEventType::LeftMouseDragged, point))
        .collect::<Result<Vec<_>, _>>()?;
    check(false)?;
    poster.mouse(CGEventType::MouseMoved, route.from, CGMouseButton::Left, 0)?;
    sleep(HOVER_DWELL);
    hover()?;
    check(false)?;
    if !pointer_at(route.from) {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "Pointer left the drag source before press",
        ));
    }
    poster.post(&press);
    let complete = track(
        &path,
        || check(true).is_ok(),
        |event| poster.post(event),
        sleep,
        || pointer_at(route.to),
        |dragged| {
            let source = route.source.process;
            if dragged && process_generation(source.pid) == Some(source) {
                CGEvent::post_to_pid(source.pid as i32, Some(&cancel_down));
                CGEvent::post_to_pid(source.pid as i32, Some(&cancel_up));
                sleep(KEY_EVENT_GAP);
            }
            let (x, y) = route.abort_point();
            CGEvent::set_location(Some(&release), CGPoint { x, y });
        },
    );
    poster.post(&release);
    if complete {
        return Ok(());
    }
    Err(BackendError::new(
        BackendErrorCode::CuaActionOutcomeUnknown,
        "Cross-window drag interrupted after press. Posted one cleanup release. Observe both windows before further input.",
    ))
}

// No fallible work between mouse-down and the caller's single release.
// Once a check fails, even transiently, the receiver is no longer authorized.
fn track<T>(
    path: &[T],
    mut current: impl FnMut() -> bool,
    mut drag: impl FnMut(&T),
    mut pause: impl FnMut(Duration),
    at_destination: impl FnOnce() -> bool,
    cancel: impl FnOnce(bool),
) -> bool {
    pause(DRAG_EDGE_DWELL);
    for (i, event) in path.iter().enumerate() {
        if !current() {
            cancel(i > 0);
            return false;
        }
        drag(event);
        pause(DRAG_STEP_GAP);
    }
    pause(DRAG_EDGE_DWELL);
    if current() && at_destination() {
        return true;
    }
    cancel(true);
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interruption_stops_at_first_failure_and_rechecks_after_final_dwell() {
        for stop in 0..=5 {
            let mut guards = 0;
            let mut events = vec![];
            let mut aborts = vec![];
            let pauses = std::cell::Cell::new(0);
            let delivered = track(
                &[1, 2, 3],
                || {
                    guards += 1;
                    guards != stop
                },
                |e| events.push(*e),
                |_| pauses.set(pauses.get() + 1),
                || {
                    assert_eq!(pauses.get(), 5);
                    stop != 5
                },
                |dragged| aborts.push(dragged),
            );
            assert_eq!(delivered, stop == 0);
            assert_eq!(events.len(), if stop == 0 { 3 } else { (stop - 1).min(3) });
            if delivered {
                assert!(aborts.is_empty());
            } else {
                assert_eq!(aborts, [stop != 1]);
            }
        }
    }
}
