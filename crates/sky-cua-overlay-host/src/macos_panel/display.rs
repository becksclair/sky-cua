//! Screen enumeration, the per-screen geometry snapshot, and the window-list
//! queries behind the capture barrier and the panels' stacking.
//!
//! Scene geometry is in `desktop_logical` (global points, top-left origin),
//! which is what `CGDisplayBounds` reports. The AppKit frame is carried only
//! so a panel can be placed on its screen.

use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{CGRect, CGSize};
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayScreenSize, CGWindowListCreate, CGWindowListOption, kCGNullWindowID,
};
use objc2_foundation::{NSNumber, NSRect, ns_string};

use crate::surface_host::geometry::{OutputGeometry, px_per_mm};

pub(super) struct ScreenInfo {
    /// The screen's frame in AppKit coordinates, for panel placement only.
    pub frame: NSRect,
    pub geometry: OutputGeometry,
}

/// One entry per attached screen, or `None` if any screen's display
/// identifier cannot be read: its global bounds would be unknown, and an
/// overlay that silently left a screen out would still report full coverage.
pub(super) fn screens(mtm: MainThreadMarker) -> Option<Vec<ScreenInfo>> {
    NSScreen::screens(mtm)
        .iter()
        .map(|screen| {
            let display_id = screen
                .deviceDescription()
                .objectForKey(ns_string!("NSScreenNumber"))?
                .downcast::<NSNumber>()
                .ok()?
                .unsignedIntValue();
            Some(ScreenInfo {
                frame: screen.frame(),
                geometry: display_geometry(
                    CGDisplayBounds(display_id),
                    CGDisplayScreenSize(display_id),
                    screen.backingScaleFactor(),
                    screen.maximumFramesPerSecond(),
                ),
            })
        })
        .collect()
}

/// Builds the host's geometry snapshot for one display from its global bounds
/// (points), physical size (millimetres), backing scale, and maximum refresh
/// rate (Hz).
fn display_geometry(
    bounds: CGRect,
    physical_mm: CGSize,
    backing_scale: f64,
    max_frames_per_second: isize,
) -> OutputGeometry {
    let width = bounds.size.width.round() as i32;
    let height = bounds.size.height.round() as i32;
    OutputGeometry {
        position: (
            bounds.origin.x.round() as i32,
            bounds.origin.y.round() as i32,
        ),
        logical_size: (width > 0 && height > 0).then_some((width, height)),
        px_per_mm: px_per_mm(
            (physical_mm.width as f32, physical_mm.height as f32),
            (bounds.size.width as f32, bounds.size.height as f32),
        ),
        // The Metal layer renders at the backing scale, so the drawable is
        // exactly the screen's pixel grid.
        render_scale: if backing_scale.is_finite() && backing_scale >= 1.0 {
            backing_scale as f32
        } else {
            1.0
        },
        refresh_mhz: i32::try_from(max_frames_per_second)
            .ok()
            .filter(|hz| *hz > 0)
            .map(|hz| hz.saturating_mul(1000)),
    }
}

/// How many of `window_ids` the window server lists as on screen. `None`
/// when the window list is unavailable.
pub(super) fn windows_on_screen(window_ids: &[u32]) -> Option<usize> {
    if window_ids.is_empty() {
        return Some(0);
    }
    let on_screen = CGWindowListCreate(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)?;
    let listed = (0..on_screen.count())
        .filter(|index| {
            // SAFETY: the index is within the array, whose values are window
            // identifiers stored directly in the pointer-sized slots.
            let value = unsafe { on_screen.value_at_index(*index) } as usize;
            u32::try_from(value).is_ok_and(|window_id| window_ids.contains(&window_id))
        })
        .count();
    Some(listed)
}

/// Where the windows `ours` sit above a stacking target.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Placement {
    /// They are the windows directly above the target.
    Directly,
    /// They are together, directly above these windows (nearest the target
    /// first), which are directly above the target.
    Over(Vec<u32>),
    /// At least one of them is below the target or apart from the others.
    Apart,
}

/// Where the windows `ours` sit above `target` in the window order. `None`
/// when `target` is not on screen or the window list is unavailable.
pub(super) fn placement_above(target: u32, ours: &[u32]) -> Option<Placement> {
    // A single snapshot ties the placement to the target's presence. A
    // target can disappear between a membership check and a second query.
    let windows = CGWindowListCreate(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)?;
    let back_to_front: Vec<u32> = (0..windows.count())
        .rev()
        .map(|index| {
            // SAFETY: as in `windows_on_screen`.
            let value = unsafe { windows.value_at_index(index) } as usize;
            u32::try_from(value).unwrap_or(0)
        })
        .collect();
    placement_above_in(&back_to_front, target, ours)
}

fn placement_above_in(back_to_front: &[u32], target: u32, ours: &[u32]) -> Option<Placement> {
    let index = back_to_front.iter().position(|id| *id == target)?;
    Some(placement(&back_to_front[index + 1..], ours))
}

fn placement(nearest_first: &[u32], ours: &[u32]) -> Placement {
    let Some(first) = nearest_first.iter().position(|id| ours.contains(id)) else {
        return if ours.is_empty() {
            Placement::Directly
        } else {
            Placement::Apart
        };
    };
    let together = nearest_first[first..]
        .get(..ours.len())
        .is_some_and(|run| run.iter().all(|id| ours.contains(id)));
    match (together, first) {
        (false, _) => Placement::Apart,
        (true, 0) => Placement::Directly,
        (true, _) => Placement::Over(nearest_first[..first].to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    use super::{Placement, display_geometry, placement, placement_above_in};
    use crate::surface_host::geometry::FALLBACK_PX_PER_MM;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
    }

    #[test]
    fn display_geometry_snapshots_bounds_scale_density_and_refresh() {
        // A 14-inch built-in Retina panel: 1512 x 982 points at 2x, 120 Hz.
        let geometry = display_geometry(
            rect(0.0, 0.0, 1512.0, 982.0),
            CGSize::new(302.0, 196.0),
            2.0,
            120,
        );
        assert_eq!(geometry.position, (0, 0));
        assert_eq!(geometry.logical_size, Some((1512, 982)));
        assert_eq!(geometry.render_scale, 2.0);
        assert_eq!(geometry.refresh_mhz, Some(120_000));
        assert!((geometry.px_per_mm - 5.0).abs() < 0.05);
    }

    #[test]
    fn display_geometry_keeps_negative_origins_and_falls_back_on_unknown_values() {
        // A display arranged left of and above the main one, reporting no
        // physical size, a zero refresh rate, and an invalid backing scale.
        let geometry = display_geometry(
            rect(-1920.0, -1080.0, 1920.0, 1080.0),
            CGSize::new(0.0, 0.0),
            0.0,
            0,
        );
        assert_eq!(geometry.position, (-1920, -1080));
        assert_eq!(geometry.logical_size, Some((1920, 1080)));
        assert_eq!(geometry.render_scale, 1.0);
        assert_eq!(geometry.refresh_mhz, None);
        assert_eq!(geometry.px_per_mm, FALLBACK_PX_PER_MM);

        let empty = display_geometry(rect(0.0, 0.0, 0.0, 0.0), CGSize::new(0.0, 0.0), 2.0, 60);
        assert_eq!(empty.logical_size, None);
    }

    #[test]
    fn a_missing_target_is_distinct_from_a_panel_that_needs_ordering() {
        let windows = [3, 2];
        assert_eq!(placement_above_in(&windows, 1, &[2]), None);
        assert_eq!(
            placement_above_in(&windows, 3, &[4]),
            Some(Placement::Apart)
        );
        assert_eq!(
            placement_above_in(&windows, 3, &[2]),
            Some(Placement::Directly)
        );
    }

    #[test]
    fn placement_reads_the_windows_between_the_target_and_ours() {
        // Nearest the target first; ours are 10 and 11.
        assert_eq!(placement(&[10, 11, 5], &[10, 11]), Placement::Directly);
        assert_eq!(placement(&[], &[]), Placement::Directly);
        // A sheet (7) and a child (8) between the target and ours.
        assert_eq!(
            placement(&[7, 8, 11, 10, 5], &[10, 11]),
            Placement::Over(vec![7, 8])
        );
        // Below the target, split by another window, or partly missing.
        assert_eq!(placement(&[5, 6], &[10, 11]), Placement::Apart);
        assert_eq!(placement(&[10, 5, 11], &[10, 11]), Placement::Apart);
        assert_eq!(placement(&[7, 10], &[10, 11]), Placement::Apart);
    }
}
