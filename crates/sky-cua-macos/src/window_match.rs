//! Correlates an Accessibility window element with a CoreGraphics window.
//!
//! macOS has no public call that returns the `CGWindowID` behind an AX window
//! element. This module does the correlation with public data only: both the
//! CoreGraphics window list and AX report a window's frame in the same global
//! point space, so an exact frame match within one process is the identity
//! key. Only a distinguishing title can break a frame tie.
//! The frame is only a key when no other CoreGraphics window of the process
//! shares it. AXMain can differ from both the front and key window.
//! Anything still ambiguous fails closed; a title alone is never identity.
//!
//! The CoreGraphics list and the AX read are taken at different instants, so a
//! window that is moving or animating can miss the frame match. Callers treat
//! `NotFound` as retryable once against a fresh window list.

use crate::types::MacWindow;

/// Frame tolerance in points. Both sources report the window-server frame, so
/// values agree exactly in practice; the tolerance only absorbs rounding.
const FRAME_TOLERANCE: f64 = 1.0;

/// Geometry and identity hints read from one element of an application's
/// `AXWindows` attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct AxWindowCandidate {
    pub title: Option<String>,
    /// `AXPosition`, global points.
    pub position: Option<(f64, f64)>,
    /// `AXSize`, points.
    pub size: Option<(f64, f64)>,
    pub minimized: bool,
    /// True when this element is the application's `AXMainWindow`.
    pub main: bool,
}

/// Result of correlating one CoreGraphics window against AX candidates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowMatch {
    /// Index into the candidate slice.
    Exact(usize),
    /// More than one candidate is indistinguishable from the target.
    Ambiguous(Vec<usize>),
    NotFound,
}

/// Finds the AX candidate that is `target`.
///
/// `app_windows_front_to_back` is every CoreGraphics window of the target's
/// process, including `target`, used to detect frame twins.
#[must_use]
pub fn match_ax_window(
    target: &MacWindow,
    app_windows_front_to_back: &[MacWindow],
    candidates: &[AxWindowCandidate],
) -> WindowMatch {
    let mut matches: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| !candidate.minimized && frame_matches(target, candidate))
        .map(|(index, _)| index)
        .collect();

    if matches.len() > 1
        && let Some(title) = target.title.as_deref().filter(|title| !title.is_empty())
    {
        let titled: Vec<usize> = matches
            .iter()
            .copied()
            .filter(|&index| candidates[index].title.as_deref() == Some(title))
            .collect();
        if !titled.is_empty() {
            matches = titled;
        }
    }

    match matches.as_slice() {
        [] => WindowMatch::NotFound,
        // Correlation runs from the CoreGraphics window to AX candidates, so a
        // lone frame match proves identity only when no other CoreGraphics
        // window of the process shares the frame. Otherwise the candidate may
        // belong to that twin (for example a borderless overlay the
        // application does not list in `AXWindows`).
        [index] if !unique_owner(target, app_windows_front_to_back, &candidates[*index]) => {
            WindowMatch::Ambiguous(matches)
        }
        [index] => WindowMatch::Exact(*index),
        _ => WindowMatch::Ambiguous(matches),
    }
}

fn unique_owner(target: &MacWindow, windows: &[MacWindow], candidate: &AxWindowCandidate) -> bool {
    windows.iter().all(|other| {
        other.pid != target.pid
            || other.window_id == target.window_id
            || !frame_matches(other, candidate)
            || target.title.as_deref().is_some_and(|title| {
                !title.is_empty()
                    && candidate.title.as_deref() == Some(title)
                    && other.title.as_deref() != Some(title)
            })
    })
}

pub(crate) fn frame_matches(target: &MacWindow, candidate: &AxWindowCandidate) -> bool {
    let (Some((x, y)), Some((width, height))) = (candidate.position, candidate.size) else {
        return false;
    };
    // A one-point border on both sides changes the size by two points.
    let bounds = &target.bounds;
    (bounds.x - x).abs() <= FRAME_TOLERANCE
        && (bounds.y - y).abs() <= FRAME_TOLERANCE
        && (bounds.right() - (x + width)).abs() <= FRAME_TOLERANCE
        && (bounds.bottom() - (y + height)).abs() <= FRAME_TOLERANCE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::desktop_rect;

    fn window(window_id: u32, z_index: usize, title: Option<&str>, frame: [f64; 4]) -> MacWindow {
        MacWindow {
            window_id,
            pid: 42,
            owner_name: "TextEdit".to_string(),
            bundle_id: Some("com.apple.TextEdit".to_string()),
            executable: None,
            title: title.map(str::to_string),
            bounds: desktop_rect(frame[0], frame[1], frame[2], frame[3]),
            layer: 0,
            on_screen: true,
            focused: z_index == 0,
            z_index,
        }
    }

    fn candidate(title: Option<&str>, frame: [f64; 4], main: bool) -> AxWindowCandidate {
        AxWindowCandidate {
            title: title.map(str::to_string),
            position: Some((frame[0], frame[1])),
            size: Some((frame[2], frame[3])),
            minimized: false,
            main,
        }
    }

    const A: [f64; 4] = [100.0, 80.0, 640.0, 480.0];
    const B: [f64; 4] = [140.0, 120.0, 640.0, 480.0];

    #[test]
    fn unique_frame_is_exact_even_when_titles_are_withheld() {
        let target = window(7, 0, None, A);
        let candidates = [
            candidate(Some("b.txt"), B, false),
            candidate(Some("a.txt"), A, true),
        ];
        assert_eq!(
            match_ax_window(&target, std::slice::from_ref(&target), &candidates),
            WindowMatch::Exact(1)
        );
    }

    #[test]
    fn identical_frames_are_separated_by_title() {
        let target = window(7, 1, Some("a.txt"), A);
        let front = window(8, 0, Some("b.txt"), A);
        let candidates = [
            candidate(Some("b.txt"), A, true),
            candidate(Some("a.txt"), A, false),
        ];
        assert_eq!(
            match_ax_window(&target, &[front, target.clone()], &candidates),
            WindowMatch::Exact(1)
        );
    }

    #[test]
    fn main_does_not_disambiguate_same_title_and_frame() {
        let front = window(8, 0, Some("Untitled"), A);
        let back = window(7, 1, Some("Untitled"), A);
        let app = [front.clone(), back.clone()];
        let candidates = [
            candidate(Some("Untitled"), A, false),
            candidate(Some("Untitled"), A, true),
        ];
        assert_eq!(
            match_ax_window(&front, &app, &candidates),
            WindowMatch::Ambiguous(vec![0, 1])
        );
        assert_eq!(
            match_ax_window(&back, &app, &candidates),
            WindowMatch::Ambiguous(vec![0, 1])
        );
    }

    #[test]
    fn lone_frame_match_is_ambiguous_when_a_twin_shares_the_frame() {
        // A borderless overlay the application does not list in AXWindows
        // sits exactly over the document window; only the document has an AX
        // counterpart, and titles are withheld.
        let overlay = window(9, 0, None, A);
        let document = window(7, 1, None, A);
        let app = [overlay.clone(), document.clone()];
        let candidates = [candidate(Some("a.txt"), A, false)];
        assert_eq!(
            match_ax_window(&overlay, &app, &candidates),
            WindowMatch::Ambiguous(vec![0])
        );
        assert_eq!(
            match_ax_window(&document, &app, &candidates),
            WindowMatch::Ambiguous(vec![0])
        );
        // With titles available the document is identified and the overlay is not.
        let titled_document = window(7, 1, Some("a.txt"), A);
        let app = [overlay.clone(), titled_document.clone()];
        assert_eq!(
            match_ax_window(&titled_document, &app, &candidates),
            WindowMatch::Exact(0)
        );
        assert_eq!(
            match_ax_window(&overlay, &app, &candidates),
            WindowMatch::Ambiguous(vec![0])
        );
    }

    #[test]
    fn title_alone_is_never_identity() {
        let target = window(7, 0, Some("a.txt"), A);
        let candidates = [candidate(Some("a.txt"), B, true)];
        assert_eq!(
            match_ax_window(&target, std::slice::from_ref(&target), &candidates),
            WindowMatch::NotFound
        );
    }

    #[test]
    fn minimized_and_frameless_candidates_are_ignored() {
        let target = window(7, 0, Some("a.txt"), A);
        let mut minimized = candidate(Some("a.txt"), A, false);
        minimized.minimized = true;
        let mut frameless = candidate(Some("a.txt"), A, false);
        frameless.size = None;
        assert_eq!(
            match_ax_window(
                &target,
                std::slice::from_ref(&target),
                &[minimized, frameless]
            ),
            WindowMatch::NotFound
        );
    }

    #[test]
    fn one_point_borders_are_allowed_but_competing_insets_are_ambiguous() {
        let target = window(7, 0, None, [99.0, 79.0, 642.0, 482.0]);
        let inset = window(8, 1, None, [101.0, 81.0, 638.0, 478.0]);
        let candidates = [candidate(None, A, true)];
        assert_eq!(
            match_ax_window(&target, std::slice::from_ref(&target), &candidates),
            WindowMatch::Exact(0)
        );
        assert_eq!(
            match_ax_window(&target, &[target.clone(), inset], &candidates),
            WindowMatch::Ambiguous(vec![0])
        );
    }

    #[test]
    fn sub_point_rounding_still_matches() {
        let target = window(7, 0, None, A);
        let candidates = [candidate(None, [100.4, 79.6, 640.0, 480.5], false)];
        assert_eq!(
            match_ax_window(&target, std::slice::from_ref(&target), &candidates),
            WindowMatch::Exact(0)
        );
    }
}
