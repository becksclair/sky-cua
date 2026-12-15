//! During a physical drag the source can be running AppKit's tracking loop.
//! Check the window server between events without waiting on that app's AX lane.

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};

use super::{MacWindow, front_process_pid, list};

type Point = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    id: u32,
    bounds: [f64; 4],
}

impl Frame {
    fn of(window: &MacWindow) -> Self {
        let b = &window.bounds;
        Self {
            id: window.window_id,
            bounds: [b.x, b.y, b.width, b.height],
        }
    }

    // A title-bar drag moves both edges. A resize moves one. AppKit can lag
    // the last posted point and rounds positions to whole points. No edge
    // may move ahead of the pointer or change at all before the first step.
    fn follows(self, current: [f64; 4], (dx, dy): Point) -> bool {
        let [x, y, w, h] = self.bounds;
        let [left, top, width, height] = current;
        let along = |shift: f64, travel: f64| {
            (travel.floor().min(0.)..=travel.ceil().max(0.)).contains(&shift)
        };
        along(left - x, dx)
            && along(left + width - (x + w), dx)
            && along(top - y, dy)
            && along(top + height - (y + h), dy)
    }
}

fn contains([x, y, w, h]: [f64; 4], at: (f64, f64)) -> bool {
    x <= at.0 && at.0 < x + w && y <= at.1 && at.1 < y + h
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ForegroundGesture {
    process: ProcessGeneration,
    parent: Frame,
    attached: Option<Frame>,
}

impl ForegroundGesture {
    pub(crate) fn new(
        window: &MacWindow,
        attached: Option<&MacWindow>,
    ) -> Result<Self, BackendError> {
        let process = process_generation(window.pid as u32).ok_or_else(|| {
            BackendError::new(BackendErrorCode::SnapshotStale, "gesture owner disappeared")
        })?;
        Ok(Self {
            process,
            parent: Frame::of(window),
            attached: attached.map(Frame::of),
        })
    }

    pub(crate) fn current(self, points: &[Point], travel: Point) -> bool {
        self.matches(&list::read_window_list(), points, travel)
            && front_process_pid() == Some(self.process.pid as i32)
            && process_generation(self.process.pid) == Some(self.process)
    }

    fn matches(self, rows: &[list::RawWindow], points: &[Point], travel: Point) -> bool {
        let pid = self.process.pid as i32;
        let visible = rows.iter().filter(|w| list::is_candidate(w));
        let Some(parent) = visible
            .clone()
            .find(|w| w.pid == pid && w.window_id == self.parent.id)
        else {
            return false;
        };
        let surface = match self.attached {
            Some(child) if self.parent.bounds == parent.bounds => child,
            None if self.parent.follows(parent.bounds, travel) => Frame {
                id: self.parent.id,
                bounds: parent.bounds,
            },
            _ => return false,
        };
        // Desktop drags can leave the source document. Inside it, reject
        // even a new covering sibling. A dialog always confines the gesture.
        points.iter().all(|&at| {
            if !contains(surface.bounds, at) {
                return self.attached.is_none();
            }
            visible
                .clone()
                .find(|w| contains(w.bounds, at))
                .is_some_and(|w| {
                    w.pid == pid && w.window_id == surface.id && w.bounds == surface.bounds
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_may_follow_only_the_distance_already_dragged() {
        let frame = Frame {
            id: 1,
            bounds: [120., 408., 510., 312.],
        };
        let moved = [112., 408., 510., 312.];
        assert!(frame.follows(moved, (-7.5, 0.)));
        assert!(frame.follows([120., 408., 495., 312.], (-30., 0.)));
        assert!(frame.follows([120., 418., 510., 302.], (0., 10.)));
        assert!(!frame.follows(moved, (0., 0.)));
        assert!(!frame.follows(moved, (-7., 0.)));
        assert!(!frame.follows(moved, (0., 10.)));
        assert!(!frame.follows([120., 408., 511., 312.], (-30., 0.)));
    }

    #[test]
    fn a_held_gesture_tracks_the_exact_visible_surface() {
        let window = list::RawWindow {
            window_id: 3,
            pid: 7,
            bounds: [20., 30., 300., 200.],
            owner_name: "Editor".into(),
            title: Some("Owner".into()),
            layer: 0,
            alpha: 1.,
            on_screen: true,
        };
        let gesture = ForegroundGesture {
            process: ProcessGeneration {
                pid: 7,
                started_at_micros: 42,
            },
            parent: Frame {
                id: 3,
                bounds: window.bounds,
            },
            attached: None,
        };
        let p = &[(80., 90.)];
        let still = (0., 0.);
        let owner = std::slice::from_ref(&window);
        assert!(gesture.matches(owner, p, still));
        assert!(gesture.matches(owner, &[(500., 90.)], still));
        assert!(!gesture.matches(&[], p, still));
        let mut other = window.clone();
        other.pid += 1;
        assert!(!gesture.matches(std::slice::from_ref(&other), p, still));
        other.pid = window.pid;
        other.bounds[0] += 1.;
        assert!(!gesture.matches(std::slice::from_ref(&other), p, still));
        assert!(gesture.matches(std::slice::from_ref(&other), p, (1., 0.)));
        assert!(!gesture.matches(std::slice::from_ref(&other), p, (-1., 0.)));
        other.window_id += 1;
        let child = ForegroundGesture {
            attached: Some(Frame {
                id: other.window_id,
                bounds: other.bounds,
            }),
            ..gesture
        };
        let rows = [other, window.clone()];
        let path = &[(20., 45.), (50., 45.), (250., 45.)];
        assert!(gesture.matches(owner, path, still));
        assert!(gesture.matches(&rows, &path[..1], still));
        assert!(!gesture.matches(&rows, path, still));
        assert!(!child.matches(&rows, &[(80., 90.), (500., 90.)], still));
        assert!(!gesture.matches(&rows, p, still));
        assert!(child.matches(&rows, p, still));
        assert!(!child.matches(owner, p, still));
        assert!(!child.matches(&rows, &[(500., 90.)], still));
        assert!(!child.matches(&rows[..1], p, still));
    }
}
