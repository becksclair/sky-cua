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
    // Clamped to a sliver at the edge the content moved toward: it
    // travelled at least from its place past that edge.
    assert_eq!(
        moved(Direction::Down, Some(sliver(345.0))),
        Some(Moved::Past(73.0))
    );
    assert_eq!(
        moved(Direction::Up, Some(sliver(526.0))),
        Some(Moved::Past(127.0))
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
