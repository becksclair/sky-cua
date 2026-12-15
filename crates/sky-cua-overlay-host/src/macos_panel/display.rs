//! Screen enumeration, the per-screen geometry snapshot, and the window-list
//! queries behind the capture barrier and the panels' stacking.
//!
//! Scene geometry is in `desktop_logical` (global points, top-left origin),
//! which is what `CGDisplayBounds` reports. The AppKit frame is carried only
//! so a panel can be placed on its screen.

use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{
    CFArray, CFDictionary, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayScreenSize, CGRectMakeWithDictionaryRepresentation,
    CGWindowListCopyWindowInfo, CGWindowListCreate, CGWindowListOption, kCGNullWindowID,
    kCGWindowBounds,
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

/// Where the panels sit above a stacking target. The window list gives a
/// settled order only for the display holding most of the target, so the panel
/// there decides. A panel on a display the target does not reach is ignored,
/// because the window server does not keep it next to the target.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Placement {
    /// No other window is between them and the target.
    Directly,
    /// The deciding panel is above the target, with these windows between
    /// them, nearest the target first. A panel on another display the target
    /// reaches is added when it is listed below the target. That can be a real
    /// order or only how the list reads, and one re-order is right for both.
    Over(Vec<u32>),
    /// The deciding panel is below the target or not on screen.
    Apart,
}

pub(super) struct TargetPlacement {
    pub order: Placement,
    /// The panel on the one display holding more of the window than any other.
    /// A tie can decide ordering but cannot tell us where to draw.
    pub unique_panel: Option<u32>,
}

/// Where `panels` (each window with its display) sit above `target` in the
/// window order. `None` when `target` is not on screen or the window list is
/// unavailable.
pub(super) fn placement_above(
    target: u32,
    panels: &[(u32, OutputGeometry)],
) -> Option<TargetPlacement> {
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
    // With one display there is nothing to tell apart.
    let bounds = (panels.len() > 1).then(|| window_bounds(target)).flatten();
    placement_above_in(&back_to_front, target, panels, bounds)
}

/// The global bounds of one window.
fn window_bounds(window_id: u32) -> Option<CGRect> {
    let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, window_id)?;
    // SAFETY: CGWindowListCopyWindowInfo returns an array of dictionaries
    // keyed by CFString window-description keys.
    let list: CFRetained<CFArray<CFDictionary<CFString, CFType>>> =
        unsafe { CFRetained::cast_unchecked(list) };
    let entry = list.get(0)?;
    let mut bounds = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0));
    // SAFETY: the key is an immutable framework constant, and the dictionary
    // is not mutated while borrowed.
    unsafe {
        let value = entry.get_unchecked(kCGWindowBounds)?;
        let value = value.downcast_ref::<CFDictionary>()?;
        CGRectMakeWithDictionaryRepresentation(Some(value), &mut bounds).then_some(bounds)
    }
}

/// `target_bounds` are the target's, or `None` when every panel must count.
fn placement_above_in(
    back_to_front: &[u32],
    target: u32,
    panels: &[(u32, OutputGeometry)],
    target_bounds: Option<CGRect>,
) -> Option<TargetPlacement> {
    let index = back_to_front.iter().position(|id| *id == target)?;
    let shares: Vec<(u32, f64)> = panels
        .iter()
        .map(|(id, output)| (*id, target_bounds.map_or(1.0, |b| overlap(b, output))))
        .collect();
    let most = shares.iter().fold(0.0, |most, (_, share)| share.max(most));
    // Equal shares still leave one panel to decide. Every panel does when the
    // target's bounds are unknown or on no display.
    let mut largest = shares
        .iter()
        .filter(|(_, area)| *area == most)
        .map(|(id, _)| *id);
    let first = largest.next();
    let known = target_bounds.is_some() && most > 0.0;
    let unique_panel = first.filter(|_| known && largest.next().is_none());
    let (mut deciding, mut reached, mut unreached) = (Vec::new(), Vec::new(), Vec::new());
    for (id, share) in shares {
        if !known || Some(id) == first {
            deciding.push(id);
        } else if share > 0.0 {
            reached.push(id);
        } else {
            unreached.push(id);
        }
    }
    Some(TargetPlacement {
        order: placement(&back_to_front[index + 1..], &deciding, &reached, &unreached),
        unique_panel,
    })
}

/// The area of `window` on one display.
fn overlap(window: CGRect, output: &OutputGeometry) -> f64 {
    let (width, height) = output.logical_size.unwrap_or_default();
    let (x, y) = (f64::from(output.position.0), f64::from(output.position.1));
    let shared = |start: f64, length: f64, from: f64, size: i32| {
        ((start + length).min(from + f64::from(size)) - start.max(from)).max(0.0)
    };
    shared(window.origin.x, window.size.width, x, width)
        * shared(window.origin.y, window.size.height, y, height)
}

/// `deciding`, `reached` and `unreached` are the panels on the display holding
/// most of the target, on others it reaches, and on the rest.
fn placement(
    nearest_first: &[u32],
    deciding: &[u32],
    reached: &[u32],
    unreached: &[u32],
) -> Placement {
    let mut highest = 0;
    for panel in deciding {
        let Some(index) = nearest_first.iter().position(|id| id == panel) else {
            return Placement::Apart;
        };
        highest = highest.max(index);
    }
    let panels = [deciding, reached, unreached].concat();
    let windows = nearest_first[..highest].iter();
    let below = reached.iter().filter(|id| !nearest_first.contains(id));
    let between: Vec<u32> = windows
        .filter(|id| !panels.contains(id))
        .chain(below)
        .copied()
        .collect();
    if between.is_empty() {
        Placement::Directly
    } else {
        Placement::Over(between)
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    use super::{Placement, display_geometry, placement};
    use crate::macos_panel::stacking::StackingRepair;
    use crate::surface_host::geometry::{FALLBACK_PX_PER_MM, OutputGeometry};

    fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
    }

    fn order_above_in(
        windows: &[u32],
        target: u32,
        panels: &[(u32, OutputGeometry)],
        bounds: Option<CGRect>,
    ) -> Option<Placement> {
        super::placement_above_in(windows, target, panels, bounds).map(|p| p.order)
    }

    #[test]
    fn only_a_unique_largest_intersection_places_the_cursor_on_separate_spaces() {
        let mut left = output(-1600, 1600, 1000);
        left.render_scale = 2.0;
        let panels = [(10, output(0, 1440, 900)), (11, left)];
        let panel = |bounds| {
            super::placement_above_in(&[1, 10, 11], 1, &panels, bounds)
                .unwrap()
                .unique_panel
        };
        let window = |x| Some(rect(x, 200.0, 560.0, 380.0));
        assert_eq!(panel(window(20.0)), Some(10));
        assert_eq!(panel(window(-340.0)), Some(11));
        assert_eq!(panel(window(-200.0)), Some(10));
        assert_eq!(panel(window(-280.0)), None);
        assert_eq!(panel(window(-2300.0)), None);
        assert_eq!(panel(None), None);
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

    fn output(x: i32, width: i32, height: i32) -> OutputGeometry {
        OutputGeometry {
            position: (x, 0),
            logical_size: Some((width, height)),
            px_per_mm: FALLBACK_PX_PER_MM,
            render_scale: 1.0,
            refresh_mhz: None,
        }
    }

    #[test]
    fn a_missing_target_is_distinct_from_a_panel_that_needs_ordering() {
        let windows = [3, 2];
        let placed = |target, panel| {
            order_above_in(&windows, target, &[(panel, output(0, 1440, 900))], None)
        };
        assert_eq!(placed(1, 2), None);
        assert_eq!(placed(3, 4), Some(Placement::Apart));
        assert_eq!(placed(3, 2), Some(Placement::Directly));
    }

    #[test]
    fn placement_reads_the_windows_between_the_target_and_ours() {
        // Nearest the target first; ours are 10 and 11.
        let placement = |windows: &[u32], ours: &[u32]| placement(windows, ours, &[], &[]);
        assert_eq!(placement(&[10, 11, 5], &[10, 11]), Placement::Directly);
        assert_eq!(placement(&[], &[]), Placement::Directly);
        // A sheet (7) and a child (8) between the target and ours.
        assert_eq!(
            placement(&[7, 8, 11, 10, 5], &[10, 11]),
            Placement::Over(vec![7, 8])
        );
        // Split by another window, which may be on one display only.
        assert_eq!(placement(&[10, 5, 11], &[10, 11]), Placement::Over(vec![5]));
        // Below the target, or partly missing.
        assert_eq!(placement(&[5, 6], &[10, 11]), Placement::Apart);
        assert_eq!(placement(&[7, 10], &[10, 11]), Placement::Apart);
    }

    /// Settled orders recorded with two displays on macOS 26.6. The host took
    /// each one for misplaced panels and re-ordered every 100 ms.
    #[test]
    fn a_panel_on_a_display_without_the_target_does_not_need_ordering() {
        const TARGET: u32 = 1;
        const COVER: u32 = 2;
        const SIBLING: u32 = 3;
        const MAIN: u32 = 10;
        const LEFT: u32 = 11;
        let panels = [
            (MAIN, output(0, 1440, 900)),
            (LEFT, output(-1600, 1600, 1000)),
        ];
        let placed = |back_to_front: &[u32], bounds| {
            order_above_in(back_to_front, TARGET, &panels, Some(bounds))
        };
        let on_main = rect(300.0, 200.0, 560.0, 380.0);

        // The other display's panel is above a cover, or below the target.
        for order in [
            [SIBLING, TARGET, MAIN, COVER, LEFT],
            [LEFT, COVER, SIBLING, TARGET, MAIN],
        ] {
            assert_eq!(placed(&order, on_main), Some(Placement::Directly));
        }
        // It is not mistaken for a window in between either.
        assert_eq!(
            placed(&[TARGET, LEFT, MAIN], on_main),
            Some(Placement::Directly)
        );
        // The target's own panel still counts.
        assert_eq!(
            placed(&[MAIN, TARGET, LEFT], on_main),
            Some(Placement::Apart)
        );
        // Once the target moves across, the other panel is the one that does.
        let on_left = rect(-1300.0, 200.0, 560.0, 380.0);
        let order = [LEFT, TARGET, MAIN];
        assert_eq!(placed(&order, on_left), Some(Placement::Apart));
    }

    /// Orders recorded with a target mostly on the left display. Once the list
    /// read this way, no ordering request changed it.
    #[test]
    fn a_target_across_an_edge_is_ordered_once_for_the_display_with_less_of_it() {
        const TARGET: u32 = 1;
        const COVER: u32 = 2;
        const SIBLING: u32 = 3;
        const MAIN: u32 = 10;
        const LEFT: u32 = 11;
        let panels = [
            (MAIN, output(0, 1440, 900)),
            (LEFT, output(-1600, 1600, 1000)),
        ];
        let across = rect(-340.0, 200.0, 560.0, 380.0);
        let placed = |back_to_front: &[u32]| {
            order_above_in(back_to_front, TARGET, &panels, Some(across)).unwrap()
        };
        assert_eq!(
            placed(&[SIBLING, TARGET, LEFT, MAIN, COVER]),
            Placement::Directly
        );

        let mut repair = StackingRepair::default();
        for (order, needed) in [
            ([SIBLING, MAIN, COVER, TARGET, LEFT], true),
            ([SIBLING, MAIN, COVER, TARGET, LEFT], false),
            ([MAIN, COVER, TARGET, LEFT, SIBLING], false),
            // A cover over the deciding panel is a new order to correct.
            ([SIBLING, MAIN, TARGET, COVER, LEFT], true),
            ([SIBLING, MAIN, TARGET, COVER, LEFT], false),
        ] {
            assert_eq!(repair.needs_order(placed(&order)), needed, "{order:?}");
        }
        // With equal halves one panel still decides, so this cannot repeat.
        let halves = rect(-280.0, 200.0, 560.0, 380.0);
        let split = [SIBLING, LEFT, COVER, TARGET, MAIN];
        assert_eq!(
            order_above_in(&split, TARGET, &panels, Some(halves)),
            Some(Placement::Over(vec![LEFT]))
        );
        // The panel on the display with most of the target has to be above it.
        assert_eq!(
            placed(&[LEFT, TARGET, MAIN, COVER, SIBLING]),
            Placement::Apart
        );
    }
}
