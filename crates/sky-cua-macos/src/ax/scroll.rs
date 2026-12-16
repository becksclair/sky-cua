//! Scrolling one region of a window that is not focused, through
//! Accessibility, with the movement read back.
//!
//! A wheel event posted to an inactive application's process does not
//! scroll it, even with the window fields a working background click carries
//! (see the macOS per-window targeting research). Two Accessibility routes
//! scroll without activating the application, moving the pointer or changing
//! the window order:
//!
//! - AppKit scroll areas own scroll bars whose `AXValue` (0 to 1 along the
//!   document) is settable. Writing it scrolls exactly that area, and reading
//!   it back confirms the move.
//! - Chromium and Electron expose neither scroll bars nor scroll actions,
//!   and report content scrolled out of a container as a 1 pt sliver clamped
//!   to its edge. `AXScrollToVisible` on such a sliver scrolls its container
//!   just far enough to show it; a visible row measured before and after
//!   confirms the move.
//!
//! The region is the nearest one around the requested element that scrolls
//! along the requested axis. A region already at the requested edge is
//! reported and nothing is sent: the enclosing region is never scrolled in
//! its place. A write that may have been delivered but moved nothing is an
//! unknown outcome, never a reason to try another route.
//!
//! The scroll-bar route follows Peekaboo's `ActionInputDriver` and the
//! sliver handling cua-driver's `ax/reveal_scroll.rs`, both MIT licensed:
//! Copyright (c) Peter Steinberger (Peekaboo) and Copyright (c) 2026 Cua AI,
//! Inc. (cua-driver).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::Duration;

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::ActionRequest;

use super::background::background_unavailable;
use super::element::{
    AxElement, AxErr, as_element, as_elements_capped, as_f64, as_point, as_size, as_string,
    cf_number, cf_string,
};
use super::lane::{JobGuard, LaneContext};
use super::ownership::descends_from;
use super::refs::AxRef;
use super::target::{Observation, stale};
use super::tree::{Names, ax_error};
use super::window::find_window;
use super::{ACTION_WAIT, AxRuntime};
use crate::permissions::{self, Permission};
use crate::types::MacWindow;
use crate::windows;

/// Points CoreGraphics assigns to one line of a line-unit wheel event, the
/// unit of `input::scroll`.
pub(crate) const POINTS_PER_LINE: f64 = 10.0;
/// Ancestors searched from the requested element for its scroll region.
const MAX_ASCENT: usize = 40;
/// Descendants of a web region visited for content past its edge.
const MAX_NODES: usize = 3_000;
const MAX_DEPTH: usize = 64;
/// Wrapper levels looked through for rows a region clips.
const MAX_WRAPPERS: usize = 4;
/// Rows whose movement is compared after a reveal.
const MAX_REFERENCES: usize = 16;
/// Children read from one element.
const MAX_CHILDREN: usize = 4_096;
/// Time for the application to apply a write before it is read back.
pub(super) const SETTLE: Duration = Duration::from_millis(150);
/// Movement smaller than this, in points or in scroll-bar units scaled to
/// points, is no movement.
const EPSILON: f64 = 0.5;

/// `[x, y, width, height]` in desktop points.
pub(crate) type Rect = [f64; 4];

/// The scroll direction along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    /// The direction of `input::scroll` line deltas, where positive
    /// `delta_y` scrolls toward the top and positive `delta_x` toward the
    /// left, with the distance in points. Diagonal or empty deltas have none.
    pub(crate) fn from_lines(delta_x: i32, delta_y: i32) -> Option<(Self, f64)> {
        let points = |lines: i32| f64::from(lines).abs() * POINTS_PER_LINE;
        match (delta_x, delta_y) {
            (0, 0) => None,
            (0, dy) => Some((if dy > 0 { Self::Up } else { Self::Down }, points(dy))),
            (dx, 0) => Some((if dx > 0 { Self::Left } else { Self::Right }, points(dx))),
            _ => None,
        }
    }

    fn vertical(self) -> bool {
        matches!(self, Self::Up | Self::Down)
    }

    /// Whether the direction moves toward the end of the document.
    fn forward(self) -> bool {
        matches!(self, Self::Down | Self::Right)
    }

    fn word(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    fn scroll_bar(self) -> &'static str {
        if self.vertical() {
            "AXVerticalScrollBar"
        } else {
            "AXHorizontalScrollBar"
        }
    }

    /// Start and length of `rect` along this axis.
    fn span(self, rect: Rect) -> (f64, f64) {
        if self.vertical() {
            (rect[1], rect[3])
        } else {
            (rect[0], rect[2])
        }
    }
}

/// What a background scroll did.
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundScroll {
    /// The region moved, as read back after the write.
    Moved { message: String },
    /// The region is already at the requested edge, so nothing was sent.
    AtBoundary { message: String },
    /// No Accessibility route applies and nothing was sent.
    Unavailable(String),
}

impl AxRuntime {
    /// Scrolls the region around the request's snapshot element in `window`
    /// through Accessibility. `delta_x` and `delta_y` are `input::scroll`
    /// lines. `web` selects the Chromium sliver route for web content.
    pub async fn background_scroll(
        &self,
        request: &ActionRequest,
        window: &MacWindow,
        app_windows: &[MacWindow],
        (delta_x, delta_y): (i32, i32),
        point: Option<(f64, f64)>,
        web: bool,
    ) -> Result<BackgroundScroll, BackendError> {
        let Some((direction, distance)) = Direction::from_lines(delta_x, delta_y) else {
            return Ok(BackgroundScroll::Unavailable(
                "only a scroll along one axis can be performed through Accessibility".to_string(),
            ));
        };
        let Some(target) = request
            .resolved_element
            .as_ref()
            .and_then(|element| element.backend_ref.as_deref())
            .and_then(AxRef::parse)
            .filter(|target| target.pid == window.pid)
        else {
            return Ok(BackgroundScroll::Unavailable(
                "the request names no element of this window from an Accessibility snapshot"
                    .to_string(),
            ));
        };
        let Some(start) = self
            .inner
            .refs
            .lock()
            .ok()
            .and_then(|refs| refs.get(&target))
        else {
            return Ok(BackgroundScroll::Unavailable(
                "the snapshot element is no longer retained; observe again".to_string(),
            ));
        };
        let observed = self.observation(request)?;
        let window = window.clone();
        let app_windows = app_windows.to_vec();
        let mutating = Arc::new(AtomicBool::new(false));
        let lane_mutating = Arc::clone(&mutating);
        let result = self
            .inner
            .lanes
            .run(window.pid, ACTION_WAIT, move |context, guard| {
                // A target that changed owner or that a dialog now blocks is
                // refused outright, never handed to the physical path.
                if let Some(observed) = &observed
                    && let Err(error) = observed.validate(context, guard, Some(&start), point)
                {
                    return Ok(Err(error));
                }
                let scroll = Scroll {
                    context,
                    guard,
                    mutating: &lane_mutating,
                    direction,
                    distance,
                };
                scroll.run(&start, &window, &app_windows, web).map(Ok)
            })
            .await;
        match result {
            Ok(Err(refused)) => Err(refused),
            Ok(Ok(scrolled)) => Ok(scrolled),
            Err(error)
                if error.code == BackendErrorCode::DesktopRequestDeadlineExceeded.as_str()
                    && mutating.load(Ordering::SeqCst) =>
            {
                Err(unknown(format!(
                    "the scroll was sent through macOS Accessibility but its lane did not answer: {}",
                    error.message
                )))
            }
            // Nothing was written, so physical input may still be used.
            Err(error) if !mutating.load(Ordering::SeqCst) && !super::must_surface(&error) => Ok(
                BackgroundScroll::Unavailable(format!("{}: {}", error.code, error.message)),
            ),
            Err(error) => Err(error),
        }
    }
}

/// The write may have scrolled the application, so the request must not be
/// repeated on any route before it is observed again.
fn unknown(message: String) -> BackendError {
    BackendError::new(
        BackendErrorCode::CuaActionOutcomeUnknown,
        format!("{message}; observe again before scrolling, since repeating it could scroll twice"),
    )
}

/// A failed write whose reply was lost may still have taken effect.
fn write_error(error: AxErr, what: &str) -> BackendError {
    if error.is_timeout() {
        unknown(format!(
            "{what} was not confirmed within the messaging timeout ({error})"
        ))
    } else {
        ax_error(error, &format!("macOS Accessibility rejected {what}"))
    }
}

struct Scroll<'a, 'g> {
    context: &'a LaneContext,
    guard: &'a JobGuard<'g>,
    mutating: &'a AtomicBool,
    direction: Direction,
    distance: f64,
}

pub(super) struct Region<'a> {
    pub observed: &'a Observation,
    pub root: &'a AxElement,
    pub frame: Rect,
    pub front: i32,
    pub point: Option<(f64, f64)>,
}

impl Region<'_> {
    pub(super) fn reveal(
        self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        mutating: &AtomicBool,
        direction: Direction,
        distance: f64,
    ) -> Result<BackgroundScroll, BackendError> {
        let chain = ancestry(self.root, Some(guard))?;
        if chain
            .last()
            .is_none_or(|link| link.element != self.observed.scope.root)
        {
            return Err(stale(
                "scrolling region no longer belongs to the observed window",
            ));
        }
        let mut pages = chain
            .iter()
            .enumerate()
            .filter(|(_, l)| l.role == "AXWebArea");
        let page = pages
            .next()
            .ok_or_else(|| background_unavailable("Select a scrolling region within a page"))?
            .0;
        if pages.next().is_some()
            || !direction.vertical()
            || chain.first().is_none_or(|link| link.role != "AXGroup")
        {
            return Err(background_unavailable(
                "Only vertical row reveal in a single document is supported",
            ));
        }
        let bounds = &self.observed.window.bounds;
        let window = [bounds.x, bounds.y, bounds.width, bounds.height];
        let scroll = Scroll {
            context,
            guard,
            mutating,
            direction,
            distance,
        };
        let result = scroll.reveal(&chain[..=page], window, Some(&self));
        // A request can expire inside the last read, even at a confirmed edge.
        guard.ensure_wanted()?;
        result
    }
}

impl Scroll<'_, '_> {
    fn run(
        &self,
        start: &AxElement,
        window: &MacWindow,
        app_windows: &[MacWindow],
        web: bool,
    ) -> Result<BackgroundScroll, BackendError> {
        let window_element =
            find_window(self.context, self.guard, &Names::new(), window, app_windows)?;
        self.guard.ensure_wanted()?;
        let chain = ancestry(start, None)?;
        let Some(top) = chain.last() else {
            return Ok(BackgroundScroll::Unavailable(
                "the snapshot element no longer answers Accessibility".to_string(),
            ));
        };
        if top.role != "AXWindow" || top.element != window_element {
            return Ok(BackgroundScroll::Unavailable(
                "the snapshot element does not belong to the requested window".to_string(),
            ));
        }
        let window_frame = [
            window.bounds.x,
            window.bounds.y,
            window.bounds.width,
            window.bounds.height,
        ];
        if web && let Some(web_area) = chain.iter().position(|link| link.role == "AXWebArea") {
            return self.reveal(&chain[..=web_area], window_frame, None);
        }
        for link in &chain {
            if link.role != "AXScrollArea" {
                continue;
            }
            match link
                .element
                .copy_attribute(&cf_string(self.direction.scroll_bar()))
            {
                Ok(bar) => {
                    if let Some(bar) = as_element(bar) {
                        return self.set_scroll_bar(&link.element, &bar);
                    }
                }
                // An area that cannot scroll along this axis leaves the
                // scroll to the one around it, as AppKit does with a wheel.
                Err(error) if error.is_unsupported() || error == AxErr::NO_VALUE => {}
                Err(error) => return Err(ax_error(error, "failed to read a scroll bar")),
            }
        }
        Ok(BackgroundScroll::Unavailable(format!(
            "no scroll area around the element offers a settable {} scroll bar",
            if self.direction.vertical() {
                "vertical"
            } else {
                "horizontal"
            }
        )))
    }

    fn begin_write(&self) -> Result<(), BackendError> {
        self.guard.begin_write()?;
        self.mutating.store(true, Ordering::SeqCst);
        self.guard.ensure_wanted()
    }

    /// The AppKit route: move the area's scroll bar by the requested
    /// distance, measured against the length of the area's content.
    fn set_scroll_bar(
        &self,
        area: &AxElement,
        bar: &AxElement,
    ) -> Result<BackgroundScroll, BackendError> {
        let value = cf_string("AXValue");
        let settable = match bar.is_settable(&value) {
            Ok(settable) => settable,
            Err(error) if error.is_unsupported() => false,
            Err(error) => return Err(ax_error(error, "failed to inspect a scroll bar")),
        };
        let read = |element: &AxElement, name: &str| {
            element
                .copy_attribute(&cf_string(name))
                .ok()
                .and_then(|value| as_f64(&value))
        };
        let (Some(current), true) = (read(bar, "AXValue"), settable) else {
            return Ok(BackgroundScroll::Unavailable(
                "the scroll area's scroll bar has no settable value".to_string(),
            ));
        };
        let minimum = read(bar, "AXMinValue").unwrap_or(0.0);
        let maximum = read(bar, "AXMaxValue").unwrap_or(1.0);
        let Some(viewport) = frame(area) else {
            return Ok(BackgroundScroll::Unavailable(
                "the scroll area reports no frame".to_string(),
            ));
        };
        let contents = area
            .copy_attribute(&cf_string("AXContents"))
            .map(|value| as_elements_capped(&value, 512).0)
            .unwrap_or_default();
        let frames: Vec<Rect> = contents.iter().filter_map(frame).collect();
        let Some(range) = scroll_range(self.direction, viewport, &frames) else {
            return Ok(BackgroundScroll::Unavailable(
                "the scroll area reports no content to measure a distance against".to_string(),
            ));
        };
        let what = "the scroll area";
        let Some(requested) = plan_scroll_bar(
            current,
            minimum,
            maximum,
            self.direction,
            self.distance,
            range,
        ) else {
            return Ok(self.at_boundary(what));
        };
        self.begin_write()?;
        bar.set_attribute(&value, &cf_number(requested))
            .map_err(|error| write_error(error, "the scroll bar value"))?;
        sleep(SETTLE);
        let after = read(bar, "AXValue");
        let Some(moved) = after.and_then(|after| {
            scroll_bar_progress(current, after, minimum, maximum, self.direction, range)
        }) else {
            return Err(unknown(format!(
                "the scroll bar value was written but read back as {after:?} from {current:.4}, not moved {}",
                self.direction.word()
            )));
        };
        Ok(BackgroundScroll::Moved {
            message: format!(
                "Scrolled {what} {} by about {moved:.0} points through macOS Accessibility without activating its window (scroll bar {current:.4} -> {:.4}).",
                self.direction.word(),
                after.unwrap_or(current),
            ),
        })
    }

    fn at_boundary(&self, what: &str) -> BackgroundScroll {
        BackgroundScroll::AtBoundary {
            message: format!(
                "Nothing was scrolled: {what} is already at its {} edge, and the region around it was left alone.",
                match self.direction {
                    Direction::Up => "top",
                    Direction::Down => "bottom",
                    Direction::Left => "left",
                    Direction::Right => "right",
                }
            ),
        }
    }

    /// The Chromium route. `chain` runs from the requested element up to
    /// its web area.
    fn reveal(
        &self,
        chain: &[Link],
        window: Rect,
        strict: Option<&Region<'_>>,
    ) -> Result<BackgroundScroll, BackendError> {
        let checked = strict.is_some();
        let web = chain.last().expect("the chain ends at the web area");
        let Some(page) =
            scan_frame(&web.element, checked)?.and_then(|rect| intersect(rect, window))
        else {
            return Ok(BackgroundScroll::Unavailable(
                "the web area has no visible frame".to_string(),
            ));
        };
        let mut container = (web, page, "page");
        for link in &chain[..chain.len() - 1] {
            let Some(rect) = scan_frame(&link.element, checked)?.filter(|rect| real_size(*rect))
            else {
                continue;
            };
            let Some(children) = edge_frames(
                &link.element,
                rect,
                self.direction,
                strict.map(|_| self.guard),
            )?
            else {
                return Ok(BackgroundScroll::Unavailable(
                    "a region around the element could not be read, so the scrolling region is unknown".to_string(),
                ));
            };
            if !scrolls_inside(self.direction, rect, page, &children) {
                continue;
            }
            // Revealing content of a region the page has cut off would
            // scroll the page too. Chromium clamps such a region's frame to
            // the page, so touching the page's edge counts as cut off.
            if !visible_inside(self.direction, rect, page) {
                return Ok(BackgroundScroll::Unavailable(
                    "the scrolling region is only partly visible, so revealing its content could scroll the page as well".to_string(),
                ));
            }
            container = (link, rect, "region");
            break;
        }
        let (link, viewport, what) = container;
        if let Some(region) = strict {
            if link.element != chain[0].element || what != "region" {
                return Err(background_unavailable(
                    "Select one fully visible scrolling region in the page",
                ));
            }
            if !same_frame(Some(viewport), Some(region.frame)) {
                return Err(stale("scrolling region moved"));
            }
            if !clear_of_edges(viewport, page) {
                return Err(background_unavailable(
                    "Cannot rule out clipping by the page",
                ));
            }
            for ancestor in &chain[1..chain.len() - 1] {
                self.guard.ensure_wanted()?;
                if !scan_frame(&ancestor.element, checked)?
                    .is_some_and(|outer| clear_of_edges(viewport, outer))
                {
                    return Err(background_unavailable(
                        "Cannot rule out clipping by an enclosing web region",
                    ));
                }
            }
        }
        let Some((nodes, branches)) = self.descendants(&link.element, viewport, checked)? else {
            return Ok(BackgroundScroll::Unavailable(format!(
                "the web {what}'s content could not be read completely, so its edge is unknown"
            )));
        };
        let rects: Vec<(Rect, bool)> = nodes.iter().map(|node| (node.1, node.2)).collect();
        let pick = pick_clamped(viewport, self.direction, self.distance, &rects);
        if let Some(region) = strict {
            // A hidden row can collapse to a 1x1 corner on the opposite
            // edge. Report an unconfirmed boundary before misalignment.
            if pick.is_none() && !confirmed_edge(viewport, self.direction, &rects) {
                return Err(background_unavailable(
                    "Cannot confirm the edge of this scrolling region",
                ));
            }
            require_column(viewport, &rects, region.point, branches)?;
            region
                .observed
                .validate(self.context, self.guard, Some(&link.element), None)?;
            if !same_frame(scan_frame(&link.element, checked)?, Some(region.frame))
                || !same_frame(
                    scan_frame(&web.element, checked)?.and_then(|r| intersect(r, window)),
                    Some(page),
                )
                || !descends_from(&link.element, &web.element, self.guard)?
                || windows::front_process_pid() != Some(region.front)
            {
                return Err(stale("page or region changed during row selection"));
            }
        }
        let Some(pick) = pick else {
            return Ok(self.at_boundary(&format!("the web {what}")));
        };
        // Rows clear of the edges, since a clipped row can turn into a
        // sliver without moving. Several, since a sticky row stays put.
        let references: Vec<usize> = rects
            .iter()
            .enumerate()
            .filter(|(_, (rect, leaf))| {
                *leaf && real_size(*rect) && clear_inside(self.direction, viewport, *rect)
            })
            .map(|(index, _)| index)
            .collect();
        let step = references.len().div_ceil(MAX_REFERENCES).max(1);
        let references: Vec<usize> = references.into_iter().step_by(step).collect();
        let container_before = scan_frame(&link.element, checked)?;
        if let Some(region) = strict {
            let (row, old, _) = &nodes[pick.index];
            let Some(&reference) = references.first() else {
                return Err(background_unavailable("No visible row can verify movement"));
            };
            // Only reveal a text leaf in this region. A nested document or
            // scroll area could consume the action instead.
            let row_chain = ancestry(row, Some(self.guard))?;
            let Some(through) = row_chain.iter().position(|l| l.element == link.element) else {
                return Err(stale("chosen row left the observed region"));
            };
            if through == 0
                || row_chain.first().is_none_or(|l| l.role != "AXStaticText")
                || row_chain[..through].iter().any(|l| {
                    matches!(
                        l.role.as_str(),
                        "AXWebArea" | "AXScrollArea" | "AXScrollBar"
                    )
                })
            {
                return Err(background_unavailable(
                    "Select a single region with text rows in one document",
                ));
            }
            // A named group can expose two lists stacked vertically with
            // all the slivers at the outer edges. A wrapper specific to one
            // list would then clip the other list's visible rows.
            for ancestor in &row_chain[1..through] {
                self.guard.ensure_wanted()?;
                if !scan_frame(&ancestor.element, checked)?
                    .is_some_and(|wrapper| shared_wrapper(viewport, wrapper, &rects))
                {
                    return Err(background_unavailable(
                        "The chosen row may belong to a nested list",
                    ));
                }
            }
            let (witness, visible, _) = &nodes[reference];
            if !descends_from(witness, &link.element, self.guard)?
                || !same_frame(scan_frame(witness, checked)?, Some(*visible))
                || !same_frame(scan_frame(row, checked)?, Some(*old))
                || !same_frame(container_before, Some(region.frame))
            {
                return Err(stale("cannot confirm the chosen row and its region"));
            }
            if !permissions::status().accessibility {
                return Err(permissions::missing_permission_error(
                    Permission::Accessibility,
                ));
            }
            if windows::front_process_pid() != Some(region.front) {
                return Err(stale("foreground changed before row reveal"));
            }
        }

        self.begin_write()?;
        nodes[pick.index]
            .0
            .perform(&cf_string("AXScrollToVisible"))
            .map_err(|error| write_error(error, "AXScrollToVisible"))?;
        sleep(SETTLE);
        if what == "region" && !same_frame(frame(&link.element), container_before) {
            return Err(unknown(
                "revealing content in the scrolling region also moved the region itself, so the page scrolled too".to_string(),
            ));
        }
        let shown = frame(&nodes[pick.index].0)
            .is_some_and(|rect| real_size(rect) && intersect(rect, viewport).is_some());
        let moves: Vec<Option<Moved>> = references
            .iter()
            .map(|&index| {
                displacement(
                    self.direction,
                    viewport,
                    Some(rects[index].0),
                    frame(&nodes[index].0),
                )
            })
            .collect();
        if strict.is_some()
            && (!shown
                || moves.iter().any(|m| {
                    !matches!(
                          m,Some(Moved::By(points) | Moved::Past(points)) if *points >= EPSILON
                    )
                }))
        {
            return Err(unknown(
                "could not confirm the reveal and movement of the visible rows".into(),
            ));
        }
        let distance = match furthest(&moves) {
            Some(Moved::By(points)) if points >= EPSILON => format!("by {points:.0} points"),
            Some(Moved::Past(points)) if points >= EPSILON => {
                // Rounding up would overstate a lower bound.
                format!("by at least {} points", (points * 10.0).floor() / 10.0)
            }
            None if shown && strict.is_none() => "an unmeasured distance".to_string(),
            _ => {
                return Err(unknown(
                    "AXScrollToVisible was sent but no visible content moved".to_string(),
                ));
            }
        };
        Ok(BackgroundScroll::Moved {
            message: format!(
                "Scrolled the web {what} {} {distance} through macOS Accessibility without activating its window.",
                self.direction.word()
            ),
        })
    }

    /// Return the framed descendants in document order and the number of
    /// branching parents, including the root and wrappers without a frame.
    /// Only ordinary scrolling skips subtrees wholly behind the viewport.
    /// `None` when the scan stopped early or a child list could not be read,
    /// since a missing sliver would then not show that the edge was reached.
    fn descendants(
        &self,
        root: &AxElement,
        viewport: Rect,
        strict: bool,
    ) -> Result<Option<(Vec<Row>, usize)>, BackendError> {
        let mut out = Vec::new();
        let Some(initial) = children(root, strict)? else {
            return Ok(None);
        };
        let mut branches = usize::from(initial.len() > 1);
        let mut stack: Vec<(AxElement, usize)> =
            initial.into_iter().rev().map(|child| (child, 1)).collect();
        let mut visited = 0;
        while let Some((element, depth)) = stack.pop() {
            visited += 1;
            if strict {
                self.guard.ensure_wanted()?;
            }
            if visited > MAX_NODES || (!strict && self.guard.is_abandoned()) {
                return Ok(None);
            }
            // A container without a frame can still hold rows, and is
            // bounded by the same depth as one with a frame.
            let rect = scan_frame(&element, strict)?;
            if !strict && rect.is_some_and(|rect| behind(self.direction, viewport, rect)) {
                continue;
            }
            let Some(kids) = children(&element, strict)? else {
                return Ok(None);
            };
            if depth >= MAX_DEPTH && !kids.is_empty() {
                return Ok(None);
            }
            let leaf = kids.is_empty();
            branches += usize::from(kids.len() > 1);
            stack.extend(kids.into_iter().rev().map(|child| (child, depth + 1)));
            if let Some(rect) = rect {
                out.push((element, rect, leaf));
            } else if strict && leaf {
                return Ok(None);
            }
        }
        Ok(Some((out, branches)))
    }
}

type Row = (AxElement, Rect, bool);

/// One element on the way from the requested element to its window.
struct Link {
    element: AxElement,
    role: String,
}

fn ancestry(start: &AxElement, strict: Option<&JobGuard<'_>>) -> Result<Vec<Link>, BackendError> {
    let mut chain = Vec::new();
    let mut current = Some(start.clone());
    while let Some(element) = current.take() {
        if let Some(guard) = strict {
            guard.ensure_wanted()?;
        }
        let read = |attribute: &str| {
            scan_read(
                element.copy_attribute(&cf_string(attribute)),
                strict.is_some(),
            )
        };
        let Some(role) = read("AXRole")?.as_deref().and_then(as_string) else {
            break;
        };
        let top = matches!(role.as_str(), "AXWindow" | "AXApplication");
        if !top && chain.len() < MAX_ASCENT {
            current = read("AXParent")?.and_then(as_element);
        }
        chain.push(Link { element, role });
    }
    if strict.is_some() && chain.last().is_none_or(|link| link.role != "AXWindow") {
        return Err(background_unavailable(
            "Cannot verify a complete path to the observed window",
        ));
    }
    Ok(chain)
}

// A strict scan can refuse an unsupported attribute, but it must preserve
// invalid references, timeouts and permission failures for the caller.
fn scan_read<T>(result: Result<T, AxErr>, strict: bool) -> Result<Option<T>, BackendError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if !strict || error.is_unsupported() => Ok(None),
        Err(error) => Err(ax_error(error, "reading the web scrolling region")),
    }
}

/// A missing AXChildren means a leaf. A truncated or unreadable list is incomplete.
fn children(element: &AxElement, strict: bool) -> Result<Option<Vec<AxElement>>, BackendError> {
    let result = element.copy_attribute(&cf_string("AXChildren"));
    if result.as_ref().is_err_and(|e| e.is_unsupported()) {
        return Ok(Some(Vec::new()));
    }
    Ok(scan_read(result, strict)?.and_then(|value| {
        let (children, dropped) = as_elements_capped(&value, MAX_CHILDREN);
        (!dropped).then_some(children)
    }))
}

/// Frames that can show a region with frame `rect` clips its content: its
/// children's, and those inside children clamped to one of its edges along
/// the axis, since a wrapper clamped to the region hides the rows past it.
/// `None` when a child list could not be read or there were too many.
fn edge_frames(
    element: &AxElement,
    rect: Rect,
    direction: Direction,
    guard: Option<&JobGuard<'_>>,
) -> Result<Option<Vec<Rect>>, BackendError> {
    let mut frames = Vec::new();
    let mut pending = vec![(element.clone(), 0)];
    while let Some((node, depth)) = pending.pop() {
        let Some(kids) = children(&node, guard.is_some())? else {
            return Ok(None);
        };
        for child in kids {
            if let Some(guard) = guard {
                guard.ensure_wanted()?;
            }
            let child_rect = scan_frame(&child, guard.is_some())?;
            if let Some(child_rect) = child_rect {
                frames.push(child_rect);
            }
            let wrapper = child_rect.is_none_or(|child_rect| {
                real_size(child_rect) && touches_edge(direction, rect, child_rect)
            });
            if wrapper && depth < MAX_WRAPPERS {
                pending.push((child, depth + 1));
            }
        }
        if frames.len() > MAX_NODES {
            return Ok(None);
        }
    }
    Ok(Some(frames))
}

pub(super) fn frame(element: &AxElement) -> Option<Rect> {
    scan_frame(element, false).ok().flatten()
}

fn scan_frame(element: &AxElement, strict: bool) -> Result<Option<Rect>, BackendError> {
    let read = |key| scan_read(element.copy_attribute(&cf_string(key)), strict);
    let Some(position) = read("AXPosition")? else {
        return Ok(None);
    };
    let Some(size) = read("AXSize")? else {
        return Ok(None);
    };
    Ok(as_point(&position)
        .zip(as_size(&size))
        .map(|((x, y), (w, h))| [x, y, w, h]))
}

/// The new scroll-bar value for moving `distance` points in `direction`
/// through content that scrolls `range` points, clamped to the bar. `None`
/// when the bar is already at that end.
pub(crate) fn plan_scroll_bar(
    current: f64,
    minimum: f64,
    maximum: f64,
    direction: Direction,
    distance: f64,
    range: f64,
) -> Option<f64> {
    let span = maximum - minimum;
    if !(span.is_finite() && span > 0.0 && range > 0.0 && current.is_finite()) {
        return None;
    }
    let step = distance / range * span;
    let signed = if direction.forward() { step } else { -step };
    let requested = (current + signed).clamp(minimum, maximum);
    ((requested - current).abs() / span * range >= EPSILON).then_some(requested)
}

/// Points a scroll bar read back at `after` moved the content in
/// `direction`. `None` when it stayed or moved the other way.
pub(crate) fn scroll_bar_progress(
    current: f64,
    after: f64,
    minimum: f64,
    maximum: f64,
    direction: Direction,
    range: f64,
) -> Option<f64> {
    let moved = (after - current) / (maximum - minimum) * range;
    let moved = if direction.forward() { moved } else { -moved };
    (moved >= EPSILON).then_some(moved)
}

/// How far the content of a scroll area with frame `viewport` scrolls along
/// the axis: the extent of its content frames less the viewport. `None`
/// without content to measure.
pub(crate) fn scroll_range(direction: Direction, viewport: Rect, contents: &[Rect]) -> Option<f64> {
    let (_, length) = direction.span(viewport);
    let (start, end) = contents.iter().fold(None, |extent, rect| {
        let (start, length) = direction.span(*rect);
        let (low, high) = extent.unwrap_or((start, start + length));
        Some((low.min(start), high.max(start + length)))
    })?;
    Some((end - start - length).max(0.0))
}

/// Whether a region with frame `rect` scrolls its own content along the
/// axis: a child lies past one of its edges, or is a sliver clamped to an
/// edge, and that edge is not also the page's edge (where the page, not the
/// region, does the clipping).
pub(crate) fn scrolls_inside(
    direction: Direction,
    rect: Rect,
    page: Rect,
    children: &[Rect],
) -> bool {
    let (start, length) = direction.span(rect);
    let end = start + length;
    let (page_start, page_length) = direction.span(page);
    let page_end = page_start + page_length;
    let own_start = (start - page_start).abs() > 1.5;
    let own_end = (end - page_end).abs() > 1.5;
    children.iter().any(|child| {
        let (child_start, child_length) = direction.span(*child);
        let sliver = child_length <= 1.5;
        let before = child_start < start - 1.0 || (sliver && child_start <= start + 1.5);
        let after = child_start + child_length > end + 1.0 || (sliver && child_start >= end - 2.5);
        (before && own_start) || (after && own_end)
    })
}

/// Whether a region with frame `rect` is wholly visible in the page: inside
/// it and, along the axis, clear of the edges a cut-off frame is clamped to.
pub(crate) fn visible_inside(direction: Direction, rect: Rect, page: Rect) -> bool {
    let (start, length) = direction.span(rect);
    let (page_start, page_length) = direction.span(page);
    contains(page, rect)
        && start - page_start > 1.5
        && (page_start + page_length) - (start + length) > 1.5
}

// AXScrollToVisible can move an enclosing scroller along either axis.
fn clear_of_edges(view: Rect, outer: Rect) -> bool {
    visible_inside(Direction::Down, view, outer) && visible_inside(Direction::Right, view, outer)
}

fn require_column(
    view: Rect,
    nodes: &[(Rect, bool)],
    point: Option<(f64, f64)>,
    branches: usize,
) -> Result<(), BackendError> {
    if !single_column(view, nodes, point) {
        return Err(background_unavailable(
            "Expected a single column of aligned text rows under the scroll point",
        ));
    }
    // Visible rows alone cannot identify the list: they can all belong
    // to one nested scroller while its siblings are clamped to an edge.
    // Exactly one parent may have more than one child in this region.
    if branches != 1 {
        return Err(background_unavailable(
            "The rows may belong to a nested list",
        ));
    }
    Ok(())
}

fn shared_wrapper(view: Rect, wrapper: Rect, nodes: &[(Rect, bool)]) -> bool {
    let visible = nodes
        .iter()
        .filter(|(rect, leaf)| *leaf && real_size(*rect) && contains(view, *rect))
        .map(|(rect, _)| *rect);
    // A clamped paragraph can overlap the last row by one point.
    if wrapper[3] <= 1.5 || visible.clone().all(|rect| contains(wrapper, rect)) {
        return true;
    }
    // A clipped paragraph wrapper may show only padding. It must touch
    // an edge, cover no visible text and be shorter than a whole row.
    touches_edge(Direction::Down, view, wrapper)
        && visible.clone().all(|r| intersect(wrapper, r).is_none())
        && visible
            .clone()
            .any(|r| clear_inside(Direction::Down, view, r) && wrapper[3] < r[3])
}

/// Chromium can expose two independent CSS scrollers as anonymous groups
/// in a single named region. A row from either group could move alone. Only
/// admit one aligned column, and require a JS point in its text span.
fn single_column(view: Rect, nodes: &[(Rect, bool)], point: Option<(f64, f64)>) -> bool {
    let mut rows = nodes.iter().filter(|(_, leaf)| *leaf).map(|(r, _)| r);
    let Some(first) = rows.next() else {
        return false;
    };
    let mut previous = f64::NEG_INFINITY;
    let mut below = false;
    std::iter::once(first).chain(rows).all(|row| {
        if (row[0] - first[0]).abs() >= 1.5
            || row[2] <= 1.5
            || point.is_some_and(|(x, y)| {
                !(row[0]..row[0] + row[2]).contains(&x)
                    || !(view[1]..view[1] + view[3]).contains(&y)
            })
        {
            return false;
        }
        let bottom = row[1] + row[3];
        // Chromium sometimes reports ordered rows above the list in
        // page coordinates. They cannot be witnesses or reveal targets.
        if real_size(*row) {
            if below
                || row[1] < previous - 0.5
                || !(contains(view, *row)
                    || (bottom <= view[1]
                        && row[0] >= view[0]
                        && row[0] + row[2] <= view[0] + view[2]))
            {
                return false;
            }
            previous = bottom;
            return true;
        }
        // Clamped slivers can overlap a clipped row by one point.
        let at_bottom = row[1] >= view[1] + view[3] - 2.5;
        if !at_bottom && (below || row[1] > view[1] + 1.5) {
            return false;
        }
        below = at_bottom;
        contains(view, *row) && bottom >= previous - 0.5
    })
}

/// No clamped sliver alone does not establish a boundary. A clipped first
/// or last row can still have a nontrivial height. Require an interior row
/// for comparison before interpreting a flush edge as a whole row.
fn confirmed_edge(view: Rect, direction: Direction, nodes: &[(Rect, bool)]) -> bool {
    let gap = |r: &Rect| {
        if direction.forward() {
            view[1] + view[3] - r[1] - r[3]
        } else {
            r[1] - view[1]
        }
    };
    let rows = nodes.iter().filter(|(_, leaf)| *leaf).map(|(r, _)| *r);
    let Some(edge) = rows.clone().min_by(|a, b| gap(a).total_cmp(&gap(b))) else {
        return false;
    };
    real_size(edge)
        && contains(view, edge)
        && (gap(&edge) > 1.5
            || rows
                .clone()
                .any(|r| clear_inside(direction, view, r) && (r[3] - edge[3]).abs() < 0.5))
}

/// A sliver chosen for revealing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ClampedPick {
    pub index: usize,
    /// Rows past the edge, 1 for the first.
    pub rows: usize,
}

/// Which clamped sliver to reveal to move about `distance` points.
///
/// Chromium's `AXScrollToVisible` centres a hidden element, so revealing
/// the k-th sliver past the edge moves the content by about half the
/// viewport plus (k - 0.5) rows at the pitch of the visible leaves. `nodes`
/// are (frame, is_leaf) in document order. `None` when nothing is clamped at
/// that edge, which means the region is already there.
pub(crate) fn pick_clamped(
    viewport: Rect,
    direction: Direction,
    distance: f64,
    nodes: &[(Rect, bool)],
) -> Option<ClampedPick> {
    let (start, length) = direction.span(viewport);
    let sliver = |rect: &Rect| direction.span(*rect).1 <= 1.5;
    let at_edge = |rect: &Rect| {
        let (position, _) = direction.span(*rect);
        if direction.forward() {
            position >= start + length - 2.5
        } else {
            position <= start + 1.5
        }
    };
    let mut clamped: Vec<usize> = nodes
        .iter()
        .enumerate()
        .filter(|(_, (rect, leaf))| *leaf && sliver(rect) && at_edge(rect))
        .map(|(index, _)| index)
        .collect();
    if clamped.is_empty() {
        return None;
    }
    if !direction.forward() {
        clamped.reverse();
    }
    let mut starts: Vec<f64> = nodes
        .iter()
        .filter(|(rect, leaf)| *leaf && !sliver(rect) && contains(viewport, *rect))
        .map(|(rect, _)| direction.span(*rect).0)
        .collect();
    starts.sort_by(f64::total_cmp);
    starts.dedup_by(|a, b| (*a - *b).abs() < 2.0);
    let mut gaps: Vec<f64> = starts.windows(2).map(|pair| pair[1] - pair[0]).collect();
    gaps.sort_by(f64::total_cmp);
    let pitch = gaps.get(gaps.len() / 2).copied().unwrap_or(40.0).max(8.0);
    let rows = ((distance - length / 2.0) / pitch + 0.5).round().max(1.0) as usize;
    let rows = rows.min(clamped.len());
    Some(ClampedPick {
        index: clamped[rows - 1],
        rows,
    })
}

/// Movement of the content, judged on a leaf that was fully visible before.
/// `None` when its frame could not be read before or after.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Moved {
    /// It moved this far in the requested direction (negative: the other way).
    By(f64),
    /// Only a sliver remains. This is a lower bound on its movement.
    Past(f64),
}

pub(crate) fn displacement(
    direction: Direction,
    viewport: Rect,
    before: Option<Rect>,
    after: Option<Rect>,
) -> Option<Moved> {
    let before = before?;
    let (old, old_length) = direction.span(before);
    let (start, length) = direction.span(viewport);
    let after = after?;
    let (new, new_length) = direction.span(after);
    // Scrolling down moves content up, toward smaller coordinates.
    let toward = if direction.forward() {
        old - new
    } else {
        new - old
    };
    if real_size(after) {
        return Some(Moved::By(toward));
    }
    // At the exit edge a sliver may be real visible text or a clamped
    // offscreen frame. Count only the distance to its inner edge.
    // A sliver at the opposite edge means the content moved the wrong way.
    let exited = if direction.forward() {
        new <= start + 1.5
    } else {
        new >= start + length - 2.5
    };
    Some(if exited {
        Moved::Past(if direction.forward() {
            old + old_length - (new + new_length).max(start)
        } else {
            new.min(start + length) - old
        })
    } else {
        Moved::By(toward.min(0.0) - EPSILON)
    })
}

/// The movement that went furthest in the requested direction, or, when
/// none did, the first one measured.
pub(crate) fn furthest(moves: &[Option<Moved>]) -> Option<Moved> {
    let amount = |moved: &Moved| match *moved {
        Moved::By(points) | Moved::Past(points) => points,
    };
    let measured = moves.iter().flatten();
    measured
        .clone()
        .filter(|moved| amount(moved) >= EPSILON)
        .max_by(|a, b| amount(a).total_cmp(&amount(b)))
        .or_else(|| measured.clone().next())
        .copied()
}

/// Whether `child` reaches an edge of `rect` along the axis.
pub(crate) fn touches_edge(direction: Direction, rect: Rect, child: Rect) -> bool {
    let (start, length) = direction.span(rect);
    let (position, extent) = direction.span(child);
    position <= start + 1.5 || position + extent >= start + length - 1.5
}

fn behind(direction: Direction, viewport: Rect, rect: Rect) -> bool {
    let (start, length) = direction.span(viewport);
    let (position, extent) = direction.span(rect);
    if direction.forward() {
        position + extent < start
    } else {
        position > start + length
    }
}

pub(crate) fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let left = a[0].max(b[0]);
    let top = a[1].max(b[1]);
    let right = (a[0] + a[2]).min(b[0] + b[2]);
    let bottom = (a[1] + a[3]).min(b[1] + b[3]);
    (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
}

pub(super) fn same_frame(a: Option<Rect>, b: Option<Rect>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().zip(b).all(|(a, b)| (a - b).abs() < EPSILON),
        _ => false,
    }
}

fn real_size(rect: Rect) -> bool {
    rect[2] > 1.5 && rect[3] > 1.5
}

/// Inside `outer`, clear of its edges along the scroll axis.
fn clear_inside(direction: Direction, outer: Rect, inner: Rect) -> bool {
    let (start, length) = direction.span(outer);
    let (position, extent) = direction.span(inner);
    contains(outer, inner) && position > start + 1.5 && position + extent < start + length - 1.5
}

fn contains(outer: Rect, inner: Rect) -> bool {
    inner[0] >= outer[0] - 0.5
        && inner[1] >= outer[1] - 0.5
        && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
        && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
}

#[cfg(test)]
mod tests;
