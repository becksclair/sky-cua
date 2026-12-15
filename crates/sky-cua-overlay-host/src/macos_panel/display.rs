//! Screen enumeration, the per-screen geometry snapshot, and the window-list
//! queries behind the capture barrier and the panels' stacking.
//!
//! Scene geometry is in `desktop_logical` (global points, top-left origin),
//! which is what `CGDisplayBounds` reports. The AppKit frame is carried only
//! so a panel can be placed on its screen.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSScreen, NSWindow};
use objc2_core_foundation::{
    CFArray, CFDictionary, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayScreenSize, CGMainDisplayID, CGRectGetMidX, CGRectGetMidY,
    CGRectIntersection, CGRectIsEmpty, CGRectMakeWithDictionaryRepresentation,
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
    /// Only meaningful with separate Spaces. An ambiguous hit hides the glyph.
    pub cursor_panel: Option<u32>,
}

/// Where `panels` (each window with its display) sit above `target` in the
/// window order. `None` when `target` is not on screen or the window list is
/// unavailable.
pub(super) fn placement_above(
    target: u32,
    panels: &[(u32, OutputGeometry)],
    separate_spaces: bool,
    mtm: MainThreadMarker,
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
    let target_at = |point: CGPoint| {
        // AppKit uses the bottom left of the primary screen as its origin.
        let height = CGDisplayBounds(CGMainDisplayID()).size.height;
        hits_window(target, |below| {
            NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(
                CGPoint::new(point.x, height - point.y),
                below,
                mtm,
            )
        })
    };
    placement_above_in(
        &back_to_front,
        target,
        panels,
        bounds,
        separate_spaces.then_some(&target_at),
    )
}

/// Check behind covers too. Bound the number of window-server calls in each
/// stacking check even when windows move during the search.
fn hits_window(target: u32, mut next: impl FnMut(isize) -> isize) -> bool {
    let mut above = 0;
    for _ in 0..8 {
        let id = next(above);
        if id <= 0 || id == above {
            break;
        }
        if id == target as isize {
            return true;
        }
        above = id;
    }
    false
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

/// With shared Spaces, all parts of the frame can be visible and no
/// `target_at` query is needed.
fn placement_above_in(
    back_to_front: &[u32],
    target: u32,
    panels: &[(u32, OutputGeometry)],
    target_bounds: Option<CGRect>,
    target_at: Option<&dyn Fn(CGPoint) -> bool>,
) -> Option<TargetPlacement> {
    let index = back_to_front.iter().position(|id| *id == target)?;
    let portions: Vec<_> = panels
        .iter()
        .filter_map(|(id, output)| Some((*id, intersection(target_bounds?, output)?)))
        .collect();
    let cursor_panel = target_at.and_then(|hit| visible_panel(&portions, hit));
    // Ordering still needs one deciding panel on shared Spaces or when we
    // cannot tell which portion is visible. Preserve the first on a tie.
    let order_panel = cursor_panel.or_else(|| {
        let area = |r: &CGRect| r.size.width * r.size.height;
        portions
            .iter()
            .rev()
            .max_by(|a, b| area(&a.1).total_cmp(&area(&b.1)))
            .map(|(id, _)| *id)
    });
    let (mut deciding, mut reached, mut unreached) = (Vec::new(), Vec::new(), Vec::new());
    for &(id, _) in panels {
        if order_panel.is_none() || Some(id) == order_panel {
            deciding.push(id);
        } else if portions.iter().any(|(panel, _)| *panel == id) {
            reached.push(id);
        } else {
            unreached.push(id);
        }
    }
    Some(TargetPlacement {
        order: placement(&back_to_front[index + 1..], &deciding, &reached, &unreached),
        cursor_panel,
    })
}

fn intersection(window: CGRect, output: &OutputGeometry) -> Option<CGRect> {
    let (width, height) = output.logical_size?;
    let screen = CGRect::new(
        CGPoint::new(f64::from(output.position.0), f64::from(output.position.1)),
        CGSize::new(f64::from(width), f64::from(height)),
    );
    let part = CGRectIntersection(window, screen);
    (!CGRectIsEmpty(part)).then_some(part)
}

/// A title-bar drag can leave a window on the display with *less* of its
/// frame. Ask AppKit which portion can actually receive a click.
fn visible_panel(portions: &[(u32, CGRect)], hit: &dyn Fn(CGPoint) -> bool) -> Option<u32> {
    if let [(id, _)] = portions {
        return Some(*id);
    }
    let mut found = portions
        .iter()
        .filter(|(_, part)| hit(CGPoint::new(CGRectGetMidX(*part), CGRectGetMidY(*part))));
    let (id, _) = found.next()?;
    found.next().is_none().then_some(*id)
}

/// The panel deciding the order, others the target reaches, and the rest.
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
        super::placement_above_in(windows, target, panels, bounds, None).map(|p| p.order)
    }

    #[test]
    fn a_title_drag_can_leave_the_visible_window_on_the_smaller_side() {
        let mut left = output(-1600, 1600, 1000);
        left.render_scale = 2.0;
        let panels = [(10, output(0, 1440, 900)), (11, left)];
        let panel = |bounds, hit: fn(CGPoint) -> bool| {
            super::placement_above_in(&[1, 10, 11], 1, &panels, bounds, Some(&hit))
                .unwrap()
                .cursor_panel
        };
        let window = |x| Some(rect(x, 200.0, 560.0, 380.0));
        // Same frame, different visible display after a title-bar drag.
        let left = |p: CGPoint| p.x < 0.0;
        let right = |p: CGPoint| p.x > 0.0;
        assert_eq!(panel(window(-320.0), right), Some(10));
        assert_eq!(panel(window(-320.0), left), Some(11));
        assert_eq!(panel(window(-224.0), left), Some(11));
        assert_eq!(panel(window(-280.0), right), Some(10));
        assert_eq!(panel(window(-280.0), |_| true), None);
        assert_eq!(panel(window(-224.0), |_| false), None);
        let unexpected = |_| panic!("only spanning windows need a hit test");
        assert_eq!(panel(window(20.0), unexpected), Some(10));
        assert_eq!(panel(window(-2300.0), unexpected), None);
        assert_eq!(panel(None, unexpected), None);
    }

    #[test]
    fn a_cover_does_not_redirect_the_hit_and_the_search_is_bounded() {
        let next = |above| match above {
            0 => 20,  // cover
            20 => 18, // sibling
            18 => 7,  // target
            _ => 0,
        };
        assert!(super::hits_window(7, next));
        assert!(!super::hits_window(9, next));
        assert!(!super::hits_window(9, |_| 20));
        let mut calls = 0;
        assert!(!super::hits_window(9, |above| {
            calls += 1;
            above + 1
        }));
        assert_eq!(calls, 8);
    }

    #[test]
    fn the_visible_panel_decides_stacking_after_a_drag() {
        let panels = [(10, output(0, 1440, 900)), (11, output(-1600, 1600, 1000))];
        let bounds = Some(rect(-320.0, 200.0, 560.0, 380.0));
        // The visible portion is on the right, but its panel is below the target.
        let order = [10, 1, 11];
        let right = |point: CGPoint| point.x > 0.0;
        let placed = super::placement_above_in(&order, 1, &panels, bounds, Some(&right)).unwrap();
        assert_eq!(placed.cursor_panel, Some(10));
        assert_eq!(placed.order, Placement::Apart);
        assert_eq!(
            order_above_in(&order, 1, &panels, bounds),
            Some(Placement::Over(vec![10]))
        );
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
