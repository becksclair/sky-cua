//! Scrolling a window that is not focused without bringing it forward.
//!
//! A wheel event posted to the window's process does not scroll it, so the
//! scroll goes through Accessibility (see `ax::scroll`) and its effect is
//! read back. When no Accessibility route applies, nothing has been sent and
//! the request takes the foreground path like other pointer input; the
//! reason is reported first among its diagnostics.

use sky_cua_macos_core::request::request_window_id;
use sky_cua_platform::diagnostics::BackendError;
use sky_cua_platform::model::{ActionOutcome, ActionRequest, DiagnosticEntry};

use super::actions::{PhysicalInput, success};
use super::focus;
use crate::ax::{self, AxRuntime, BackgroundScroll};
use crate::permissions;

/// The scroll moved the region through Accessibility.
const ACCESSIBILITY_SCROLL: &str = "AccessibilityScroll";
/// The region was already at the requested edge; nothing was sent.
const SCROLL_BOUNDARY: &str = "ScrollBoundaryReached";
/// No Accessibility route applied, so the window is brought to the front.
const BACKGROUND_SCROLL_UNAVAILABLE: &str = "BackgroundScrollUnavailable";

/// How a scroll request continues.
#[derive(Debug)]
pub(super) enum Route {
    /// The request is finished.
    Done(ActionOutcome),
    /// Physical input follows. A diagnostic says why the window could not be
    /// scrolled in the background.
    Physical(Option<DiagnosticEntry>),
}

/// Scrolls an unfocused window's region through Accessibility when `input`
/// is a scroll of a snapshot element. A focused window, or a request that
/// names no window, keeps the physical path.
pub(super) async fn background(
    ax: &AxRuntime,
    request: &ActionRequest,
    input: &PhysicalInput,
) -> Result<Route, BackendError> {
    let PhysicalInput::Scroll {
        delta_x, delta_y, ..
    } = *input
    else {
        return Ok(Route::Physical(None));
    };
    let Some(window_id) = request_window_id(request) else {
        return Ok(Route::Physical(None));
    };
    let windows_front_to_back = ax.windows().await.rows;
    let Some(window) = windows_front_to_back
        .iter()
        .find(|window| window.window_id == window_id)
    else {
        // The physical path reports the missing window.
        return Ok(Route::Physical(None));
    };
    if window.focused || !permissions::status().accessibility {
        return Ok(Route::Physical(None));
    }
    let app_windows = focus::app_windows(&windows_front_to_back, window.pid);
    let web = ax::hosts_chromium_engine(window);
    let result = ax
        .background_scroll(
            request,
            window,
            &app_windows,
            (delta_x, delta_y),
            input.snapshot_point(),
            web,
        )
        .await?;
    Ok(route(window_id, result))
}

fn route(window_id: u32, result: BackgroundScroll) -> Route {
    let done = |message: String, code: &str| {
        let mut outcome = success(&message);
        outcome.diagnostics.push(DiagnosticEntry {
            code: code.to_string(),
            message,
            details: None,
        });
        Route::Done(outcome)
    };
    match result {
        BackgroundScroll::Moved { message } => done(message, ACCESSIBILITY_SCROLL),
        BackgroundScroll::AtBoundary { message } => done(message, SCROLL_BOUNDARY),
        BackgroundScroll::Unavailable(reason) => Route::Physical(Some(DiagnosticEntry {
            code: BACKGROUND_SCROLL_UNAVAILABLE.to_string(),
            message: format!(
                "macOS window {window_id} could not be scrolled in the background, so it is brought to the front for a physical scroll"
            ),
            details: Some(reason),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmed_scroll_finishes_the_request() {
        let Route::Done(outcome) = route(
            9,
            BackgroundScroll::Moved {
                message: "Scrolled the scroll area down by 30 points".to_string(),
            },
        ) else {
            panic!("a confirmed scroll must not fall through to physical input");
        };
        assert!(outcome.success);
        assert_eq!(outcome.diagnostics[0].code, ACCESSIBILITY_SCROLL);
    }

    #[test]
    fn a_boundary_finishes_the_request_without_claiming_movement() {
        let Route::Done(outcome) = route(
            9,
            BackgroundScroll::AtBoundary {
                message: "Nothing was scrolled: already at its top edge".to_string(),
            },
        ) else {
            panic!("a region at its edge must not be scrolled physically");
        };
        assert!(outcome.message.starts_with("Nothing was scrolled"));
        assert_eq!(outcome.diagnostics[0].code, SCROLL_BOUNDARY);
    }

    #[test]
    fn an_unavailable_route_reports_the_foreground_fallback() {
        let Route::Physical(Some(diagnostic)) = route(
            9,
            BackgroundScroll::Unavailable("no scroll bar".to_string()),
        ) else {
            panic!("an unavailable route must explain the physical fallback");
        };
        assert_eq!(diagnostic.code, BACKGROUND_SCROLL_UNAVAILABLE);
        assert!(diagnostic.message.contains("window 9"));
        assert!(diagnostic.message.contains("brought to the front"));
        assert_eq!(diagnostic.details.as_deref(), Some("no scroll bar"));
    }
}
