//! An inter-application drag can cross bare desktop, never a third window.
//! While AppKit tracks the drag, use the window server instead of blocking on AX.
use super::{MacWindow, front_process_pid, list, process};
use crate::displays::enumerate_displays;
use sky_cua_platform::model::{DisplayInfo, DisplayRef, RectF};
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};

pub(crate) type Point = (f64, f64);

#[derive(Clone, Debug)]
pub(crate) struct Identity {
    pub window: MacWindow,
    pub process: ProcessGeneration,
    displays: Vec<DisplayInfo>,
}

impl Identity {
    pub(crate) fn capture(window: &MacWindow) -> Option<Self> {
        Some(Self {
            window: window.clone(),
            process: process_generation(window.pid as u32)?,
            displays: enumerate_displays(),
        })
    }

    pub(crate) fn maps(&self, at: Point, display: &DisplayRef) -> bool {
        contains(&self.window.bounds, at)
            && self.displays.iter().any(|d| {
                DisplayRef::from(d) == *display
                    && d.scale_factor.is_some()
                    && contains(&d.logical_rect, at)
            })
    }
}

fn contains(b: &RectF, (x, y): Point) -> bool {
    x >= b.x && y >= b.y && x < b.x + b.width && y < b.y + b.height
}

pub(crate) struct Route {
    pub source: Identity,
    pub destination: Identity,
    pub from: Point,
    pub to: Point,
}

const WINDOW_SERVER: &str =
    "/System/Library/PrivateFrameworks/SkyLight.framework/Versions/A/Resources/WindowServer";

// The software cursor can cover the next press after a drag. Require both
// the cursor level and the kernel-reported WindowServer executable. The Dock
// and Notification Center exceptions only cover their per-display canvases.
fn system_canvas(
    row: &list::RawWindow,
    displays: &[DisplayInfo],
    owner: impl FnOnce(i32) -> process::ProcessInfo,
) -> bool {
    let bundle = match row.layer {
        objc2_core_graphics::kCGCursorWindowLevel => {
            return owner(row.pid).executable.as_deref() == Some(WINDOW_SERVER);
        }
        20 => "com.apple.dock",
        21 => "com.apple.notificationcenterui",
        _ => return false,
    };
    displays.iter().any(|d| {
        let r = &d.logical_rect;
        row.bounds == [r.x, r.y, r.width, r.height]
    }) && owner(row.pid).bundle_id.as_deref() == Some(bundle)
}

fn obstacles<'a>(
    rows: &'a [list::RawWindow],
    displays: &[DisplayInfo],
    dragging: Option<i32>,
) -> Vec<&'a list::RawWindow> {
    rows.iter()
        .filter(|row| {
            row.on_screen
                && row.alpha > 0.
                && row.layer >= 0
                && row.owner_name != list::OVERLAY_HOST_PROCESS
                && !system_canvas(row, displays, process::process_info)
                && !(row.layer == objc2_core_graphics::kCGDraggingWindowLevel
                    && dragging.is_some_and(|source| {
                        row.pid == source || row.owner_name == "Window Server"
                    }))
        })
        .collect()
}

fn front_window<'a>(rows: &[&'a list::RawWindow], at: Point) -> Option<&'a list::RawWindow> {
    rows.iter().copied().find(|row| {
        let [x, y, w, h] = row.bounds;
        x <= at.0 && at.0 < x + w && y <= at.1 && at.1 < y + h
    })
}

impl Route {
    pub fn abort_point(&self) -> Point {
        let rows = list::read_window_list();
        let w = &self.source.window;
        let rows = obstacles(&rows, &enumerate_displays(), Some(w.pid));
        let r = &w.bounds;
        if process_generation(self.source.process.pid) == Some(self.source.process) {
            for at in [
                self.from,
                (r.x + 8., r.y + 8.),
                (r.x + r.width - 8., r.y + 8.),
            ] {
                if front_window(&rows, at).is_some_and(|row| {
                    row.pid == w.pid
                        && row.window_id == w.window_id
                        && row.bounds == [r.x, r.y, r.width, r.height]
                }) {
                    return at;
                }
            }
        }
        // Never aim an abort release at a newly exposed app or the receiver.
        (-1_000_000., -1_000_000.)
    }

    pub fn current(&self, focused: bool, dragging: bool) -> bool {
        let rows = list::read_window_list();
        self.matches(&rows, &enumerate_displays(), process_generation, dragging)
            && (!focused || front_process_pid() == Some(self.source.window.pid))
    }

    fn matches(
        &self,
        rows: &[list::RawWindow],
        displays: &[DisplayInfo],
        generation: impl Fn(u32) -> Option<ProcessGeneration>,
        dragging: bool,
    ) -> bool {
        let a = &self.source.window;
        let b = &self.destination.window;
        if a.pid == b.pid || a.window_id == b.window_id {
            return false;
        }
        for endpoint in [&self.source, &self.destination] {
            let w = &endpoint.window;
            let r = &w.bounds;
            if generation(w.pid as u32) != Some(endpoint.process)
                || displays != endpoint.displays
                || !rows.iter().any(|row| {
                    row.pid == w.pid
                        && row.window_id == w.window_id
                        && row.on_screen
                        && row.layer == w.layer
                        && row.bounds == [r.x, r.y, r.width, r.height]
                })
            {
                return false;
            }
        }
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        if !(1.0..=32768.0).contains(&dx.hypot(dy)) {
            return false;
        }
        // The front window and display can only change at a rectangle edge.
        // Check each open interval and boundary, even for sub-point popups.
        let rows = obstacles(rows, displays, dragging.then_some(a.pid));
        let mut cuts = vec![0., 1.];
        for [x, y, w, h] in rows
            .iter()
            .map(|r| r.bounds)
            .chain(displays.iter().map(|d| {
                let r = &d.logical_rect;
                [r.x, r.y, r.width, r.height]
            }))
        {
            for t in [
                (x - self.from.0) / dx,
                (x + w - self.from.0) / dx,
                (y - self.from.1) / dy,
                (y + h - self.from.1) / dy,
            ] {
                if t > 0. && t < 1. {
                    cuts.push(t);
                }
            }
        }
        cuts.sort_unstable_by(f64::total_cmp);
        cuts.dedup();
        let midpoints = cuts.windows(2).map(|w| (w[0] + w[1]) / 2.);
        cuts.iter().copied().chain(midpoints).all(|t| {
            let at = (self.from.0 + dx * t, self.from.1 + dy * t);
            if displays
                .iter()
                .filter(|d| contains(&d.logical_rect, at))
                .count()
                != 1
            {
                return false;
            }
            match front_window(&rows, at) {
                Some(row) if row.window_id == a.window_id => t != 1.,
                Some(row) if row.window_id == b.window_id => t != 0.,
                None => t != 0. && t != 1.,
                _ => false,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::tests::{display, window};

    #[test]
    fn a_cursor_at_the_next_press_is_not_a_cover() {
        let mut row = list::RawWindow {
            window_id: 3,
            pid: 203,
            owner_name: "Window Server".into(),
            title: None,
            layer: objc2_core_graphics::kCGCursorWindowLevel,
            alpha: 1.,
            on_screen: true,
            bounds: [175., 421., 28., 40.],
        };
        let screens = [display("primary", 0, true, [0., 0., 1440., 900.])];
        let server = |pid| process::ProcessInfo {
            executable: (pid == 203).then(|| WINDOW_SERVER.to_owned()),
            ..Default::default()
        };
        assert!(system_canvas(&row, &screens, server));
        assert!(!system_canvas(&row, &screens, |_| Default::default()));
        assert!(!system_canvas(&row, &screens, |_| process::ProcessInfo {
            executable: Some("/tmp/WindowServer".into()),
            ..Default::default()
        }));
        row.layer -= 1;
        assert!(!system_canvas(&row, &screens, server));
    }

    #[test]
    fn only_exact_system_canvases_are_transparent() {
        let bounds = [-1920., 0., 1920., 1080.];
        let screens = [display("left", 1, false, bounds)];
        for (layer, bundle) in [
            (20, "com.apple.dock"),
            (21, "com.apple.notificationcenterui"),
        ] {
            let mut row = list::RawWindow {
                window_id: 3,
                pid: 42,
                owner_name: "Dock".into(),
                title: None,
                layer,
                alpha: 1.,
                on_screen: true,
                bounds,
            };
            let owner = |pid| process::ProcessInfo {
                bundle_id: (pid == 42).then(|| bundle.to_owned()),
                ..Default::default()
            };
            assert!(system_canvas(&row, &screens, owner));
            assert!(!system_canvas(&row, &screens, |_| process::ProcessInfo {
                bundle_id: Some("other".into()),
                ..Default::default()
            }));
            assert!(!system_canvas(&row, &screens, |_| Default::default()));
            row.bounds[3] -= 1.;
            assert!(!system_canvas(&row, &screens, owner));
        }
    }

    #[test]
    fn both_processes_frames_scales_and_the_whole_path_must_survive() {
        let mut displays = vec![
            display("a", 0, true, [0., 0., 1440., 900.]),
            display("b", 1, false, [-1920., 0., 1920., 1080.]),
        ];
        displays[1].scale_factor = Some(1.);
        let generation = |pid| {
            Some(ProcessGeneration {
                pid,
                started_at_micros: 42,
            })
        };
        let make = |id, x| {
            let mut w = window(id, id as i32, "App", None, "Doc");
            w.bounds.x = x;
            Identity {
                window: w,
                process: generation(id).unwrap(),
                displays: displays.clone(),
            }
        };
        let route = Route {
            source: make(1, 0.),
            destination: make(2, -800.),
            from: (150., 150.),
            to: (-150., 150.),
        };
        let rows = [&route.source, &route.destination].map(|id| list::RawWindow {
            window_id: id.window.window_id,
            pid: id.window.pid,
            owner_name: "App".into(),
            title: Some("Doc".into()),
            layer: 0,
            alpha: 1.,
            on_screen: true,
            bounds: [id.window.bounds.x, 0., 800., 600.],
        });
        assert!(route.matches(&rows, &displays, generation, false));
        assert!(
            route
                .destination
                .maps(route.to, &DisplayRef::from(&displays[1]))
        );
        assert!(
            !route
                .destination
                .maps(route.to, &DisplayRef::from(&displays[0]))
        );
        for n in 0..2 {
            let mut shifted = rows.clone();
            shifted[n].bounds[0] += 1.;
            assert!(!route.matches(&shifted, &displays, generation, false));
            assert!(!route.matches(
                &rows,
                &displays,
                |pid| Some(ProcessGeneration {
                    pid,
                    started_at_micros: if pid == rows[n].pid as u32 { 43 } else { 42 }
                }),
                false
            ));
        }
        let mut cover = rows[0].clone();
        cover.window_id = 3;
        cover.bounds = [-37.25, 140., 0.1, 20.];
        cover.layer = 101;
        assert!(!route.matches(
            &[cover, rows[0].clone(), rows[1].clone()],
            &displays,
            generation,
            false
        ));
        assert!(!route.matches(&rows, &displays[..1], generation, false));
        displays[1].scale_factor = Some(2.);
        assert!(!route.matches(&rows, &displays, generation, false));
    }
}
