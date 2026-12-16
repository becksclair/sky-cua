//! Bringing a window forward: for `activate_window`, and before physical
//! input that `delivery` could not post to the window's process.
//!
//! Activation is application-level (`windows::activate_application`), and
//! raising the specific window is an AX call (`AxRuntime::raise_window`).
//! macOS applies activation asynchronously, so the result is verified by
//! polling the CoreGraphics window list for a short, bounded settle period.

use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{
    ActionRequest, CaptureScope, CoordinateSpace, DiagnosticEntry, RectF,
};

use super::window_order::WindowOrder;
use crate::ax::AxRuntime;
use crate::types::MacWindow;
use crate::windows;

/// Longest wait for the window server to report the window as focused.
const FOCUS_SETTLE_TIMEOUT: Duration = Duration::from_millis(300);
const FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Diagnostic code for a focus request whose effect could not be confirmed.
pub(super) const WINDOW_FOCUS_UNVERIFIED: &str = "WindowFocusUnverified";

/// What happened while bringing one window forward.
#[derive(Debug)]
pub(super) struct FocusReport {
    pub window_id: u32,
    /// The window list reported the window as focused before the deadline.
    pub focused: bool,
    /// `NSRunningApplication` activation was declined; macOS activation is
    /// cooperative, so the AX raise still ran and may have succeeded.
    pub activation_error: Option<BackendError>,
    /// `AXRaise` failed; the application may still have been activated.
    pub raise_error: Option<BackendError>,
}

impl FocusReport {
    pub fn diagnostics(&self) -> Vec<DiagnosticEntry> {
        let mut diagnostics = Vec::new();
        if let Some(error) = self.activation_error.as_ref() {
            diagnostics.push(DiagnosticEntry {
                code: error.code.to_string(),
                message: format!(
                    "Activating the application of macOS window {} was declined; the window was raised through Accessibility",
                    self.window_id
                ),
                details: Some(error.message.clone()),
            });
        }
        if let Some(error) = self.raise_error.as_ref() {
            diagnostics.push(DiagnosticEntry {
                code: error.code.to_string(),
                message: format!(
                    "Raising macOS window {} through Accessibility failed; only its application was activated",
                    self.window_id
                ),
                details: Some(error.message.clone()),
            });
        }
        if !self.focused {
            diagnostics.push(DiagnosticEntry {
                code: WINDOW_FOCUS_UNVERIFIED.to_string(),
                message: format!(
                    "macOS window {} was not reported as focused within {} ms of activation",
                    self.window_id,
                    FOCUS_SETTLE_TIMEOUT.as_millis()
                ),
                details: None,
            });
        }
        diagnostics
    }
}

/// Activates `window`'s application, raises the window, and waits briefly for
/// the window server to report it focused. Activation is cooperative on
/// macOS and may be declined, so the AX raise runs either way. The call fails
/// only when activation failed and the window still did not come forward;
/// every other problem is reported in the result.
pub(super) async fn focus_window(
    ax: &AxRuntime,
    order: &WindowOrder,
    window: &MacWindow,
    windows_front_to_back: &[MacWindow],
) -> Result<FocusReport, BackendError> {
    if let Some(turn) = super::cua::Turn::current() {
        turn.begin_write()?;
    }
    let app_windows = app_windows(windows_front_to_back, window.pid);
    // This raise is requested, so earlier input must not be blamed for it.
    let attempt = order.activating(&app_windows.iter().map(|w| w.window_id).collect::<Vec<_>>());
    let activation_error = windows::activate_application(window).err();
    if let Some(turn) = super::cua::Turn::current() {
        turn.begin_write()?;
    }
    let raise_error = ax.raise_window(window, &app_windows).await.err();
    let focused = wait_until_focused(ax, window.window_id).await;
    if focused {
        attempt.confirm();
    } else if let Some(error) = activation_error {
        return Err(error);
    }
    Ok(FocusReport {
        window_id: window.window_id,
        focused,
        activation_error,
        raise_error,
    })
}

/// What the request's window needs before input may go through the HID tap.
#[derive(Debug)]
pub(super) enum FocusNeed<'a> {
    AlreadyFocused(&'a MacWindow),
    Activate(&'a MacWindow),
}

/// The frame the request's snapshot captured its window at, when the capture
/// was of that window. A display capture says nothing about one window.
pub(super) fn captured_window_frame(request: &ActionRequest) -> Option<&RectF> {
    let capture = request.resolved_capture.as_ref()?;
    window_capture_frame(
        &capture.capture_scope,
        capture
            .source_logical_rect
            .as_ref()
            .or(capture.logical_rect.as_ref()),
    )
}

fn window_capture_frame<'a>(
    scope: &CaptureScope,
    logical_rect: Option<&'a RectF>,
) -> Option<&'a RectF> {
    logical_rect.filter(|frame| {
        *scope == CaptureScope::Window && frame.space == CoordinateSpace::DesktopLogical
    })
}

/// Whether two frames in desktop points are the same frame. The window
/// server reports both, so they are equal unless the window changed; the
/// tolerance only absorbs float formatting.
fn same_frame(a: &RectF, b: &RectF) -> bool {
    const TOLERANCE: f64 = 0.5;
    (a.x - b.x).abs() < TOLERANCE
        && (a.y - b.y).abs() < TOLERANCE
        && (a.width - b.width).abs() < TOLERANCE
        && (a.height - b.height).abs() < TOLERANCE
}

/// Whether the requested window still exists where the snapshot saw it and
/// must be brought forward. A window missing from the list, or at another
/// frame than `captured_frame`, is a stale snapshot: every coordinate in the
/// request was taken from the old frame.
pub(super) fn physical_input_focus_need<'a>(
    window_id: u32,
    windows_front_to_back: &'a [MacWindow],
    captured_frame: Option<&RectF>,
) -> Result<FocusNeed<'a>, BackendError> {
    let window = windows_front_to_back
        .iter()
        .find(|window| window.window_id == window_id)
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::SnapshotStale,
                format!(
                    "macOS window {window_id} targeted by this action is gone; observe again with get_app_state before acting"
                ),
            )
        })?;
    if let Some(captured) = captured_frame
        && !same_frame(captured, &window.bounds)
    {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            format!(
                "macOS window {window_id} moved or was resized since the snapshot (captured at ({}, {}) {}x{}, now at ({}, {}) {}x{}), so physical input was not sent; observe again with get_app_state before acting",
                captured.x,
                captured.y,
                captured.width,
                captured.height,
                window.bounds.x,
                window.bounds.y,
                window.bounds.width,
                window.bounds.height
            ),
        ));
    }
    Ok(if window.focused {
        FocusNeed::AlreadyFocused(window)
    } else {
        FocusNeed::Activate(window)
    })
}

/// Confirm the original recipient still owns this window at the same frame.
pub(super) fn pointer_recipient<'a>(
    original: &MacWindow,
    windows: &'a [MacWindow],
) -> Result<&'a MacWindow, BackendError> {
    let id = original.window_id;
    match physical_input_focus_need(id, windows, Some(&original.bounds))? {
        FocusNeed::AlreadyFocused(window) if window.pid == original.pid => Ok(window),
        FocusNeed::AlreadyFocused(_) => Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            format!("macOS window {id} changed owners before input, observe again"),
        )),
        FocusNeed::Activate(_) => Err(BackendError::new(
            BackendErrorCode::ActionRequiresPhysicalInput,
            format!("macOS window {id} lost focus before physical input could be sent"),
        )),
    }
}

/// Gates physical input on the focus attempt: input is posted only when the
/// window server reports the requested window focused.
pub(super) fn physical_input_focus_result(
    window_id: u32,
    attempt: Result<FocusReport, BackendError>,
) -> Result<Vec<DiagnosticEntry>, BackendError> {
    let activation_error = match attempt {
        Ok(report) if report.focused => return Ok(report.diagnostics()),
        Ok(report) => report.activation_error.map(|error| error.message),
        Err(error) => Some(error.message),
    };
    let mut message = format!(
        "macOS window {window_id} could not be brought to the front within {} ms, so physical input was not sent",
        FOCUS_SETTLE_TIMEOUT.as_millis()
    );
    if let Some(activation_error) = activation_error {
        message.push_str(&format!("; activation error: {activation_error}"));
    }
    Err(BackendError::new(
        BackendErrorCode::ActionRequiresPhysicalInput,
        message,
    ))
}

/// Every window of `pid` in front-to-back order.
pub(super) fn app_windows(windows_front_to_back: &[MacWindow], pid: i32) -> Vec<MacWindow> {
    let mut app_windows: Vec<MacWindow> = windows_front_to_back
        .iter()
        .filter(|window| window.pid == pid)
        .cloned()
        .collect();
    app_windows.sort_by_key(|window| window.z_index);
    app_windows
}

/// The `CGWindowID` the request's snapshot targeted, from its focused app's
/// `window_handle`.
pub(crate) fn request_window_id(request: &ActionRequest) -> Option<u32> {
    request
        .resolved_focused_app
        .as_ref()
        .and_then(|app| app.window_handle.as_deref())
        .and_then(parse_window_handle)
}

/// Parses a `CGWindowID` written in decimal (the contract `window_id` form)
/// or as `0x`-prefixed hexadecimal.
pub(super) fn parse_window_handle(value: &str) -> Option<u32> {
    let value = value.trim();
    match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => value.parse().ok(),
    }
}

async fn wait_until_focused(ax: &AxRuntime, window_id: u32) -> bool {
    let deadline = Instant::now() + FOCUS_SETTLE_TIMEOUT;
    loop {
        if ax
            .windows()
            .await
            .rows
            .iter()
            .any(|window| window.window_id == window_id && window.focused)
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(FOCUS_POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::desktop_rect;

    #[test]
    fn parses_decimal_and_hex_window_handles() {
        assert_eq!(parse_window_handle("1234"), Some(1234));
        assert_eq!(parse_window_handle(" 0x4d2 "), Some(1234));
        assert_eq!(parse_window_handle("hwnd:0x10"), None);
        assert_eq!(parse_window_handle(""), None);
    }

    #[test]
    fn app_windows_keep_one_process_in_front_to_back_order() {
        let windows = vec![
            window(30, 7, 2),
            window(10, 7, 0),
            window(20, 8, 1),
            window(40, 7, 3),
        ];

        let ids: Vec<u32> = app_windows(&windows, 7)
            .iter()
            .map(|window| window.window_id)
            .collect();

        assert_eq!(ids, vec![10, 30, 40]);
    }

    #[test]
    fn focus_report_diagnostics_are_structured() {
        let report = FocusReport {
            window_id: 5,
            focused: false,
            activation_error: None,
            raise_error: Some(BackendError::new(
                sky_cua_platform::diagnostics::BackendErrorCode::PermissionRequired,
                "grant Accessibility",
            )),
        };

        let codes: Vec<String> = report
            .diagnostics()
            .into_iter()
            .map(|diagnostic| diagnostic.code)
            .collect();

        assert_eq!(codes, vec!["PermissionRequired", WINDOW_FOCUS_UNVERIFIED]);
    }

    #[test]
    fn request_naming_no_window_posts_to_current_focus() {
        let mut request = ActionRequest {
            action: sky_cua_platform::model::ActionName::TypeText,
            appshot_id: None,
            snapshot_id: None,
            element_index: None,
            arguments: serde_json::Value::Null,
            resolved_element: None,
            resolved_target_element: None,
            resolved_capture: None,
            resolved_focused_app: None,
            environment: None,
        };
        assert_eq!(request_window_id(&request), None);

        request.resolved_focused_app = Some(sky_cua_platform::model::FocusedApp {
            app_id: "com.apple.TextEdit".to_string(),
            name: "TextEdit".to_string(),
            pid: Some(7),
            desktop_file_id: None,
            app_user_model_id: None,
            window_handle: None,
            toolkit_guess: None,
            window_title: None,
            display: None,
        });
        assert_eq!(request_window_id(&request), None);

        if let Some(app) = request.resolved_focused_app.as_mut() {
            app.window_handle = Some("30".to_string());
        }
        assert_eq!(request_window_id(&request), Some(30));
    }

    #[test]
    fn a_window_that_moved_or_resized_since_the_snapshot_is_a_stale_snapshot() {
        let windows = vec![window(30, 7, 0)];
        let captured_here = desktop_rect(0.0, 0.0, 10.0, 10.0);
        assert!(physical_input_focus_need(30, &windows, Some(&captured_here)).is_ok());

        for captured_elsewhere in [
            desktop_rect(40.0, 0.0, 10.0, 10.0),
            desktop_rect(0.0, 0.0, 10.0, 25.0),
        ] {
            let error =
                physical_input_focus_need(30, &windows, Some(&captured_elsewhere)).unwrap_err();
            assert_eq!(error.code, BackendErrorCode::SnapshotStale.as_str());
            assert!(error.message.contains("moved or was resized"));
        }
    }

    #[test]
    fn only_a_window_capture_pins_the_window_frame() {
        let frame = desktop_rect(5.0, 6.0, 300.0, 200.0);
        assert_eq!(
            window_capture_frame(&CaptureScope::Window, Some(&frame)),
            Some(&frame)
        );
        assert_eq!(window_capture_frame(&CaptureScope::Window, None), None);
        for scope in [CaptureScope::Display, CaptureScope::PrimaryDisplay] {
            assert_eq!(window_capture_frame(&scope, Some(&frame)), None);
        }
    }

    #[test]
    fn vanished_request_window_is_a_stale_snapshot() {
        let windows = vec![window(10, 7, 0)];

        let error = physical_input_focus_need(30, &windows, None).unwrap_err();

        assert_eq!(error.code, BackendErrorCode::SnapshotStale.as_str());
        assert!(error.message.contains("30"));
        assert!(error.message.contains("observe again"));
    }

    #[test]
    fn focused_request_window_is_not_reactivated() {
        let mut focused = window(30, 7, 1);
        focused.focused = true;
        let windows = vec![window(10, 8, 0), focused];

        assert!(matches!(
            physical_input_focus_need(30, &windows, None),
            Ok(FocusNeed::AlreadyFocused(window)) if window.window_id == 30
        ));
        assert!(matches!(
            physical_input_focus_need(10, &windows, None),
            Ok(FocusNeed::Activate(window)) if window.window_id == 10
        ));
    }

    #[test]
    fn a_pointer_target_must_survive_activation_at_its_original_frame() {
        let original = window(30, 7, 1);
        let mut current = original.clone();
        let check = |current: &MacWindow| {
            pointer_recipient(&original, std::slice::from_ref(current))
                .map(|w| w.z_index)
                .map_err(|e| e.code)
        };
        assert_eq!(
            check(&current),
            Err(BackendErrorCode::ActionRequiresPhysicalInput.as_str())
        );
        current.focused = true;
        current.z_index = 0;
        assert_eq!(check(&current), Ok(0));
        current.pid = 8;
        assert_eq!(
            check(&current),
            Err(BackendErrorCode::SnapshotStale.as_str())
        );
        current.pid = 7;
        current.bounds.x += 20.0;
        assert_eq!(
            check(&current),
            Err(BackendErrorCode::SnapshotStale.as_str())
        );
    }

    #[test]
    fn request_window_focused_by_the_attempt_allows_input() {
        let report = FocusReport {
            window_id: 30,
            focused: true,
            activation_error: Some(BackendError::new(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "declined",
            )),
            raise_error: None,
        };

        let diagnostics = physical_input_focus_result(30, Ok(report)).unwrap();

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].code,
            BackendErrorCode::ActionUnsupportedForEnvironment.as_str()
        );
    }

    #[test]
    fn request_window_left_unfocused_blocks_input() {
        let declined = physical_input_focus_result(
            30,
            Err(BackendError::new(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "macOS declined to activate application pid 7 for window 30",
            )),
        )
        .unwrap_err();
        assert_eq!(
            declined.code,
            BackendErrorCode::ActionRequiresPhysicalInput.as_str()
        );
        assert!(declined.message.contains("physical input was not sent"));
        assert!(declined.message.contains("macOS declined to activate"));

        let unverified = physical_input_focus_result(
            30,
            Ok(FocusReport {
                window_id: 30,
                focused: false,
                activation_error: None,
                raise_error: None,
            }),
        )
        .unwrap_err();
        assert_eq!(
            unverified.code,
            BackendErrorCode::ActionRequiresPhysicalInput.as_str()
        );
        assert!(!unverified.message.contains("activation error"));
    }

    fn window(window_id: u32, pid: i32, z_index: usize) -> MacWindow {
        MacWindow {
            window_id,
            pid,
            owner_name: "App".to_string(),
            bundle_id: None,
            executable: None,
            title: None,
            bounds: desktop_rect(0.0, 0.0, 10.0, 10.0),
            layer: 0,
            on_screen: true,
            focused: false,
            z_index,
        }
    }
}
