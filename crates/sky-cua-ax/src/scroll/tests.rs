use super::*;

// Geometry read from the Brave scroll fixture: an `overflow: auto` region
// inside a page, and rows scrolled out of view clamped to 1 pt slivers at
// the bottom edge of whichever of the two clips them.
const PAGE: Rect = [80.0, 237.0, 850.0, 423.0];
const REGION: Rect = [104.0, 345.0, 322.0, 182.0];

fn row(y: f64) -> Rect {
    [105.0, y, 100.0, 18.0]
}

fn sliver(y: f64) -> Rect {
    [105.0, y, 100.0, 1.0]
}

#[test]
fn line_deltas_map_to_one_direction_in_points() {
    assert_eq!(Direction::from_lines(0, -3), Some((Direction::Down, 30.0)));
    assert_eq!(Direction::from_lines(0, 2), Some((Direction::Up, 20.0)));
    assert_eq!(Direction::from_lines(4, 0), Some((Direction::Left, 40.0)));
    assert_eq!(Direction::from_lines(-1, 0), Some((Direction::Right, 10.0)));
    assert_eq!(Direction::from_lines(0, 0), None);
    assert_eq!(Direction::from_lines(1, 1), None);
}

#[test]
fn a_clamped_row_can_still_have_one_point_visible() {
    // Both Brave and Electron left one point of an 18 pt row visible
    // after a 47 pt scroll. Its starting bottom was 48 pt from the edge.
    let view = [530.0, 439.0, 158.0, 80.0];
    let before = [530.0, 469.0, 102.0, 18.0];
    let after = [530.0, 439.0, 102.0, 1.0];
    assert_eq!(
        displacement(Direction::Down, view, Some(before), Some(after)),
        Some(Moved::Past(47.0))
    );
    let before = [530.0, 471.0, 102.0, 18.0];
    let after = [530.0, 518.0, 102.0, 1.0];
    assert_eq!(
        displacement(Direction::Up, view, Some(before), Some(after)),
        Some(Moved::Past(47.0))
    );
}

#[test]
fn a_scroll_bar_moves_by_the_distance_over_the_content_range() {
    // 30 points through a 6400 pt document in a 440 pt area.
    let range = scroll_range(
        Direction::Down,
        [120.0, 260.0, 300.0, 440.0],
        &[[120.0, 260.0, 283.0, 6400.0]],
    )
    .unwrap();
    assert_eq!(range, 5960.0);
    let next = plan_scroll_bar(0.0, 0.0, 1.0, Direction::Down, 30.0, range).unwrap();
    assert!((next - 30.0 / 5960.0).abs() < 1e-9);
    let back = plan_scroll_bar(0.5, 0.0, 1.0, Direction::Up, 30.0, range).unwrap();
    assert!((back - (0.5 - 30.0 / 5960.0)).abs() < 1e-9);
}

#[test]
fn a_scroll_bar_at_the_requested_end_is_a_boundary_not_a_write() {
    assert_eq!(
        plan_scroll_bar(0.0, 0.0, 1.0, Direction::Up, 30.0, 5960.0),
        None
    );
    assert_eq!(
        plan_scroll_bar(1.0, 0.0, 1.0, Direction::Down, 30.0, 5960.0),
        None
    );
    // Near the end the move is clamped, not refused.
    assert_eq!(
        plan_scroll_bar(0.999, 0.0, 1.0, Direction::Down, 30.0, 5960.0),
        Some(1.0)
    );
    // Content that fits has nothing to scroll.
    assert_eq!(
        plan_scroll_bar(0.0, 0.0, 1.0, Direction::Down, 30.0, 0.0),
        None
    );
    assert_eq!(
        plan_scroll_bar(f64::NAN, 0.0, 1.0, Direction::Down, 30.0, 10.0),
        None
    );
}

#[test]
fn the_range_spans_every_content_frame() {
    let viewport = [440.0, 260.0, 340.0, 440.0];
    let contents = [[449.0, 259.0, 198.0, 22.0], [449.0, 2039.0, 198.0, 22.0]];
    assert_eq!(
        scroll_range(Direction::Down, viewport, &contents),
        Some(1362.0)
    );
    assert_eq!(scroll_range(Direction::Down, viewport, &[]), None);
    assert_eq!(
        scroll_range(Direction::Down, viewport, &[[449.0, 259.0, 198.0, 22.0]]),
        Some(0.0)
    );
}

#[test]
fn an_overflow_region_scrolls_but_a_block_the_page_cuts_off_does_not() {
    let region_rows = [row(346.0), row(490.0), sliver(526.0), sliver(526.0)];
    assert!(scrolls_inside(Direction::Down, REGION, PAGE, &region_rows));
    // At its top the region has nothing above, but it still scrolls along
    // the axis: scrolling up is a boundary, never the page's turn.
    assert!(scrolls_inside(Direction::Up, REGION, PAGE, &region_rows));

    // A plain block ending at the page's bottom edge, its rows clamped there.
    let block = [104.0, 539.0, 802.0, 121.0];
    let block_rows = [row(539.0), row(635.0), sliver(659.0), sliver(659.0)];
    assert!(!scrolls_inside(Direction::Down, block, PAGE, &block_rows));

    // A wrapper whose children all fit.
    let lead = [104.0, 261.0, 802.0, 72.0];
    assert!(!scrolls_inside(
        Direction::Down,
        lead,
        PAGE,
        &[row(261.0), row(285.0)]
    ));
}

#[test]
fn the_first_clamped_row_is_revealed_for_a_short_scroll() {
    let mut nodes: Vec<(Rect, bool)> = (0..7)
        .map(|i| (row(346.0 + 24.0 * f64::from(i)), true))
        .collect();
    nodes.push(([105.0, 514.0, 100.0, 13.0], true));
    let first = nodes.len();
    nodes.extend((0..112).map(|_| (sliver(526.0), true)));
    assert!(single_column(REGION, &nodes, Some((160., 400.))));
    assert!(shared_wrapper(REGION, [105., 526., 320., 1.], &nodes));
    assert!(confirmed_edge(REGION, Direction::Up, &nodes));

    let pick = pick_clamped(REGION, Direction::Down, 30.0, &nodes).unwrap();
    assert_eq!(
        pick,
        ClampedPick {
            index: first,
            rows: 1
        }
    );
    // About 300 points is half the region plus about 8.5 rows of 24.
    assert_eq!(
        pick_clamped(REGION, Direction::Down, 300.0, &nodes)
            .unwrap()
            .rows,
        9
    );
    // Nothing is clamped to the top: the region is at its start.
    assert_eq!(pick_clamped(REGION, Direction::Up, 30.0, &nodes), None);
}

#[test]
fn scrolling_up_counts_from_the_nearest_clamped_row_above() {
    let mut nodes: Vec<(Rect, bool)> = (0..4).map(|_| (sliver(345.0), true)).collect();
    nodes.extend((0..7).map(|i| (row(350.0 + 24.0 * f64::from(i)), true)));
    assert_eq!(
        pick_clamped(REGION, Direction::Up, 30.0, &nodes),
        Some(ClampedPick { index: 3, rows: 1 })
    );
}

#[test]
fn movement_is_measured_on_a_previously_visible_row() {
    let before = row(400.0);
    let moved = |direction, after| displacement(direction, REGION, Some(before), after);
    assert_eq!(
        moved(Direction::Down, Some(row(304.0))),
        Some(Moved::By(96.0))
    );
    assert_eq!(
        moved(Direction::Up, Some(row(454.0))),
        Some(Moved::By(54.0))
    );
    // Seen unchanged: a reveal that moved nothing.
    assert_eq!(moved(Direction::Down, Some(before)), Some(Moved::By(0.0)));
    // Exclude the last point when a sliver remains at the exit edge.
    assert_eq!(
        moved(Direction::Down, Some(sliver(345.0))),
        Some(Moved::Past(72.0))
    );
    assert_eq!(
        moved(Direction::Up, Some(sliver(526.0))),
        Some(Moved::Past(126.0))
    );
    // A sliver at the other edge moved the wrong way; an unread frame
    // proves nothing.
    assert!(matches!(
        moved(Direction::Down, Some(sliver(526.0))),
        Some(Moved::By(points)) if points < 0.0
    ));
    assert_eq!(moved(Direction::Up, None), None);
    assert_eq!(
        displacement(Direction::Down, REGION, None, Some(before)),
        None
    );
}

#[test]
fn a_reference_row_must_clear_the_viewport_edges() {
    assert!(clear_inside(Direction::Down, REGION, row(400.0)));
    // Clipped to 4 points at the top edge: it can become a sliver in place.
    assert!(!clear_inside(
        Direction::Up,
        REGION,
        [105.0, 345.0, 100.0, 4.0]
    ));
    assert!(contains(REGION, [105.0, 345.0, 100.0, 4.0]));
}

#[test]
fn rectangles_clip_and_contain() {
    assert_eq!(intersect(PAGE, REGION), Some(REGION));
    assert_eq!(
        intersect([0.0, 0.0, 10.0, 10.0], [20.0, 20.0, 5.0, 5.0]),
        None
    );
    assert!(contains(PAGE, REGION));
    assert!(!contains(REGION, PAGE));
}

#[test]
fn a_region_the_page_cut_off_is_not_wholly_visible() {
    assert!(visible_inside(Direction::Down, REGION, PAGE));
    // Seen live with the page scrolled 220 points: the region's frame is
    // clamped to the page's top edge rather than reaching above it.
    let clamped = [104.0, 237.0, 322.0, 70.0];
    assert!(contains(PAGE, clamped));
    assert!(!visible_inside(Direction::Down, clamped, PAGE));
    assert!(!visible_inside(
        Direction::Up,
        [104.0, 600.0, 322.0, 60.0],
        PAGE
    ));
    assert!(!visible_inside(
        Direction::Down,
        [104.0, 200.0, 322.0, 182.0],
        PAGE
    ));
}

#[test]
fn only_a_read_back_in_the_requested_direction_confirms_a_scroll_bar_write() {
    let progress = |after, direction| scroll_bar_progress(0.5, after, 0.0, 1.0, direction, 1000.0);
    assert!(progress(0.53, Direction::Down).is_some_and(|moved| (moved - 30.0).abs() < 1e-9));
    assert!(progress(0.47, Direction::Up).is_some_and(|moved| (moved - 30.0).abs() < 1e-9));
    assert_eq!(progress(0.5, Direction::Down), None);
    assert_eq!(progress(0.47, Direction::Down), None);
    assert_eq!(progress(0.53, Direction::Up), None);
}

#[test]
fn rows_behind_a_wrapper_clamped_to_the_region_show_it_scrolls() {
    // The wrapper is clamped to the region, so on its own it shows nothing.
    let wrapper = [105.0, 346.0, 320.0, 180.0];
    assert!(!scrolls_inside(Direction::Down, REGION, PAGE, &[wrapper]));
    assert!(touches_edge(Direction::Down, REGION, wrapper));
    // Its rows include slivers clamped to the region's bottom edge.
    let mut frames = vec![wrapper, row(346.0), row(370.0)];
    frames.extend((0..3).map(|_| sliver(526.0)));
    assert!(scrolls_inside(Direction::Down, REGION, PAGE, &frames));
    // A row well inside is no wrapper.
    assert!(!touches_edge(Direction::Down, REGION, row(400.0)));
}

#[test]
fn the_row_that_moved_furthest_judges_the_reveal() {
    // A sticky row stayed while the content moved.
    assert_eq!(
        furthest(&[Some(Moved::By(0.0)), None, Some(Moved::By(111.0))]),
        Some(Moved::By(111.0))
    );
    assert_eq!(
        furthest(&[Some(Moved::By(40.0)), Some(Moved::Past(73.0))]),
        Some(Moved::Past(73.0))
    );
    // Nothing moved forward: the first measurement stands, and is refused.
    assert_eq!(
        furthest(&[None, Some(Moved::By(-3.0)), Some(Moved::By(0.0))]),
        Some(Moved::By(-3.0))
    );
    assert_eq!(furthest(&[None, None]), None);
}

#[test]
fn web_rows_must_belong_to_one_column_under_the_requested_point() {
    let mut nodes = vec![(row(350.), true), (sliver(525.), true)];
    assert!(single_column(REGION, &nodes, Some((130., 360.))));
    assert!(!single_column(REGION, &nodes, Some((280., 360.))));
    for extra in [sliver(440.), row(350.)] {
        assert!(!single_column(
            REGION,
            &[(row(350.), true), (extra, true)],
            None
        ));
    }
    nodes.push(([240., 525., 90., 1.], true));
    assert!(!single_column(REGION, &nodes, None));
    assert!(!single_column(REGION, &nodes, Some((280., 360.))));
}

#[test]
fn an_intermediate_scroll_area_can_clip_a_region_clear_of_the_page() {
    let outer = [100., 345., 370., 215.];
    assert!(visible_inside(Direction::Down, REGION, PAGE));
    assert!(!visible_inside(Direction::Down, REGION, outer));
}

#[test]
fn no_sliver_does_not_confirm_a_partially_visible_edge() {
    let mut nodes = [(row(346.), true), (row(370.), true), (row(394.), true)];
    assert!(confirmed_edge(REGION, Direction::Up, &nodes));
    assert!(confirmed_edge(REGION, Direction::Down, &nodes));
    nodes[0].0[3] = 9.;
    assert!(!confirmed_edge(REGION, Direction::Up, &nodes));
    nodes[2].0 = [105., 517., 90., 9.];
    assert!(!confirmed_edge(REGION, Direction::Down, &nodes));
    assert!(!confirmed_edge(REGION, Direction::Down, &[(REGION, true)]));
}

#[test]
fn a_corner_sliver_does_not_confirm_the_opposite_edge() {
    // Brave and Electron, four paragraphs and eight points of upward clipping.
    let view = [0., 0., 270., 60.];
    let nodes = [
        ([0., 0., 93., 10.], true),
        ([0., 16., 95., 18.], true),
        ([0., 40., 95., 18.], true),
        ([269., 59., 1., 1.], true),
    ];
    assert!(pick_clamped(view, Direction::Up, 120., &nodes).is_none());
    assert!(!confirmed_edge(view, Direction::Up, &nodes));
    assert!(!single_column(view, &nodes, None));
}

#[test]
fn aligned_lists_with_only_outer_slivers_can_still_scroll_independently() {
    let rows = [
        (sliver(345.), true),
        (row(370.), true),
        (row(445.), true),
        (sliver(526.), true),
    ];
    assert!(single_column(REGION, &rows, Some((130., 375.))));
    assert!(!shared_wrapper(REGION, [104., 435., 322., 92.], &rows));
    assert!(shared_wrapper(REGION, [105., 346., 320., 181.], &rows));
    assert!(shared_wrapper(REGION, sliver(526.), &rows));
    assert!(shared_wrapper(REGION, [105., 517., 320., 10.], &rows));
    assert!(!shared_wrapper(REGION, [105., 416., 320., 10.], &rows));
    assert!(!shared_wrapper(REGION, [105., 477., 320., 50.], &rows));
}

#[test]
fn nested_list_can_supply_every_visible_row() {
    let rows = [
        (row(346.), true),
        (row(370.), true),
        (row(394.), true),
        (sliver(526.), true), // hidden inner row
        (sliver(526.), true), // hidden outer row
    ];
    let picked = pick_clamped(REGION, Direction::Down, 30., &rows).unwrap();
    assert_eq!(picked.index, 3);
    assert!(shared_wrapper(REGION, REGION, &rows));
    for point in [None, Some((130., 371.))] {
        assert!(require_column(REGION, &rows, point, 1).is_ok());
        assert!(require_column(REGION, &rows, point, 2).is_err());
    }
}

#[test]
fn vertical_reveal_needs_clearance_on_both_axes() {
    assert!(clear_of_edges(REGION, PAGE));
    for left in [80., 608.] {
        let clamped = [left, 345., 322., 182.];
        assert!(visible_inside(Direction::Down, clamped, PAGE));
        assert!(!clear_of_edges(clamped, PAGE));
    }
}

#[test]
fn web_scan_preserves_strict_failures_and_ordinary_absence() {
    for (error, code) in [
        (
            AxErr::CANNOT_COMPLETE,
            BackendErrorCode::DesktopRequestDeadlineExceeded,
        ),
        (AxErr::INVALID_ELEMENT, BackendErrorCode::SnapshotStale),
    ] {
        assert_eq!(
            scan_read::<()>(Err(error), true).unwrap_err().code,
            code.as_str()
        );
        assert_eq!(scan_read::<()>(Err(error), false).unwrap(), None);
    }
    for absent in [AxErr::ATTRIBUTE_UNSUPPORTED, AxErr::NO_VALUE] {
        assert_eq!(scan_read::<()>(Err(absent), true).unwrap(), None);
    }
}

#[test]
fn chromium_can_report_ordered_rows_above_the_viewport_between_top_slivers_and_visible_text() {
    // At 231 points of scroll, Chromium can leave five complete row
    // frames in page coordinates above the named region.
    let mut nodes = [
        (sliver(345.), true),
        (sliver(345.), true),
        (row(235.), true),
        (row(259.), true),
        (row(283.), true),
        (row(307.), true),
        ([105., 345., 99., 4.], true),
        (row(355.), true),
        (row(379.), true),
        (sliver(526.), true),
    ];
    assert!(single_column(REGION, &nodes, Some((130., 360.))));
    assert!(shared_wrapper(REGION, REGION, &nodes));
    nodes.swap(3, 4);
    assert!(!single_column(REGION, &nodes, None));
    nodes.swap(3, 4);
    nodes.swap(2, 7);
    assert!(!single_column(REGION, &nodes, None));
}
