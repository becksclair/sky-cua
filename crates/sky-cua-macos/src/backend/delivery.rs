//! Choosing how one physical input reaches the window its request names.
//!
//! Input that takes effect in an application that is not active is posted
//! straight to the window's process. This can still raise a window without
//! changing the frontmost application. Key events go to the process and supported
//! pointer events name the window. Everything else brings the window to the front
//! first and goes through the HID tap. The choice is reported as a
//! diagnostic on the action outcome.

use sky_cua_macos_core::request::request_window_id;
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionRequest, DiagnosticEntry};

use super::actions::{Background, PhysicalInput};
use super::focus::{self, FocusNeed};
use super::window_order::WindowOrder;
use crate::ax::{self, AxRuntime};
use crate::input::window_events::{self, Activation, GestureTarget, WindowAddress};
use crate::types::{MacWindow, MouseButton};
use crate::windows::ForegroundGesture;

/// The input was posted directly to the target process.
pub(super) const PROCESS_TARGETED_INPUT: &str = "ProcessTargetedInput";
/// Diagnostic code: the input was not posted to the target process, so the
/// window was brought to the front instead; `details` says why.
pub(super) const PROCESS_TARGETED_INPUT_UNAVAILABLE: &str = "ProcessTargetedInputUnavailable";

/// Where one input is posted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum DeliveryRoute {
    /// Foreground input. A measured native field can also address its own process.
    Hid,
    /// Physical pointer input scoped to the observed foreground surface.
    HidGesture(ForegroundGesture),
    /// Key events to the process with this pid.
    ProcessKeys(i32),
    WindowGesture(GestureTarget),
    /// Left clicks addressed to one window of a process.
    WindowClick {
        address: WindowAddress,
        activation: Activation,
    },
}

impl DeliveryRoute {
    /// After activation and the last AX read, key focus must still point to
    /// the recipient. Window-addressed pointer events do not need key focus.
    pub(super) fn accepts_focus(self, key_pid: Option<i32>, front: Option<i32>) -> bool {
        match self {
            Self::WindowClick { .. } | Self::WindowGesture(_) => true,
            Self::ProcessKeys(pid) => key_pid == Some(pid),
            Self::Hid | Self::HidGesture(_) => key_pid.is_some() && key_pid == front,
        }
    }
}

/// The route one input is posted on, with the diagnostics of choosing it.
#[derive(Debug)]
pub(super) struct Delivery {
    pub route: DeliveryRoute,
    pub diagnostics: Vec<DiagnosticEntry>,
}

/// Prepares the request's window for `input` and picks the route.
///
/// A request that names no window posts to the current focus. An already
/// focused window needs no activation. Both routes require foreground focus
/// even if plain typing can address a measured field's process directly.
/// A vanished window fails the action so input never lands on whatever window is in
/// front instead, and so does a window that moved or was resized since the
/// snapshot when the input is posted at a snapshot point. An unfocused window
/// receives the input in its process when [`keys_route`] or [`click_route`]
/// allows it; otherwise it is brought to the front, which is reported with a
/// [`PROCESS_TARGETED_INPUT_UNAVAILABLE`] diagnostic, and the action fails if
/// that does not happen.
pub(super) async fn prepare(
    ax: &AxRuntime,
    order: &WindowOrder,
    request: &ActionRequest,
    input: &PhysicalInput,
) -> Result<Delivery, BackendError> {
    let Some(window_id) = request_window_id(request) else {
        return Ok(Delivery {
            route: DeliveryRoute::Hid,
            diagnostics: Vec::new(),
        });
    };
    let inventory = ax.windows().await;
    let windows_front_to_back = &inventory.rows;
    let point = input.snapshot_point();
    let window = match focus::physical_input_focus_need(
        window_id,
        windows_front_to_back,
        focus::captured_window_frame(request).filter(|_| point.is_some()),
    )? {
        FocusNeed::AlreadyFocused(window) => {
            return foreground(
                ax,
                window,
                &inventory,
                request.snapshot_id.as_deref(),
                input,
                Vec::new(),
            )
            .await;
        }
        FocusNeed::Activate(window) => window,
    };

    let app_windows = || focus::app_windows(windows_front_to_back, window.pid);
    let attached = inventory
        .scopes
        .get(&window_id)
        .is_some_and(|s| s.attached.is_some());
    let background = match input.background()? {
        Background::LeftClick | Background::Gesture(_) if attached => Err(unavailable(
            window,
            "Pointer",
            "the target has an attached dialog".into(),
        )),
        Background::Keys => {
            let receives_keys = ax.window_receives_keys(window, &app_windows()).await;
            keys_route(window, receives_keys)
        }
        Background::LeftClick | Background::Gesture(_) if !window_events::is_available() => {
            Err(unavailable(
                window,
                "Pointer",
                "CGEventSetWindowLocation is not available on this macOS version".to_string(),
            ))
        }
        Background::Move => Err(move_unavailable(window)),
        Background::Gesture(gesture) => {
            if let Some(reason) = gesture_unavailable_reason(
                ax::hosts_chromium_engine(window),
                app_is_active(windows_front_to_back, window.pid),
            ) {
                Err(unavailable(window, "Pointer", reason.to_string()))
            } else {
                let target = GestureTarget::new(window, gesture)?;
                if !ax
                    .gesture_in_document(window, &app_windows(), gesture)
                    .await?
                {
                    return Err(BackendError::new(
                        BackendErrorCode::ActionUnsupportedForEnvironment,
                        "background gestures require points inside one visible Chromium document",
                    ));
                }
                Ok(Delivery {
                    route: DeliveryRoute::WindowGesture(target),
                    diagnostics: vec![delivered(window, "Pointer")],
                })
            }
        }
        // Chromium needs no click at an AX activation point. Its AppKit
        // notices must finish before the requested mouse-down.
        Background::LeftClick if ax::hosts_chromium_engine(window) => {
            Ok(click_delivery(window, Activation::Chromium))
        }
        // The application is active, so the synthetic deactivation that
        // ends a primed click would leave the user's own application
        // believing it is not.
        Background::LeftClick if app_is_active(windows_front_to_back, window.pid) => {
            Err(unavailable(
                window,
                "Pointer",
                "the window's application is the active one".to_string(),
            ))
        }
        Background::LeftClick => {
            let refusal = ax
                .background_click_refusal(window, &app_windows(), point)
                .await;
            click_route(window, refusal)
        }
        Background::None => {
            let kind = if matches!(input, PhysicalInput::PressKeys(_)) {
                "Keyboard"
            } else {
                "Physical"
            };
            Err(unavailable(window, kind, NO_PROCESS_ROUTE.to_string()))
        }
    };
    let unavailable = match background {
        Ok(delivery) => return Ok(delivery),
        Err(diagnostic) => diagnostic,
    };
    let attempt = focus::focus_window(ax, order, window, windows_front_to_back).await;
    let diagnostics = focus::physical_input_focus_result(window_id, attempt)
        .map_err(|error| with_process_route_reason(error, &unavailable))?;
    let mut delivery = foreground(
        ax,
        window,
        &inventory,
        request.snapshot_id.as_deref(),
        input,
        diagnostics,
    )
    .await
    .map_err(|error| with_process_route_reason(error, &unavailable))?;
    delivery.diagnostics.insert(0, unavailable);
    Ok(delivery)
}

/// The frontmost app's focused window can still be under a floating panel.
/// Check the actual recipient after any activation, before moving the pointer.
async fn foreground(
    ax: &AxRuntime,
    window: &MacWindow,
    inventory: &ax::Inventory,
    snapshot: Option<&str>,
    input: &PhysicalInput,
    diagnostics: Vec<DiagnosticEntry>,
) -> Result<Delivery, BackendError> {
    let mut route = DeliveryRoute::Hid;
    if let Some(point) = input.snapshot_point() {
        let refreshed;
        let current = if window.focused {
            inventory
        } else {
            refreshed = ax.windows().await;
            &refreshed
        };
        let window = focus::pointer_recipient(window, &current.rows)?;
        let hit = ax
            .window_receives_pointer(window, current, snapshot, point)
            .await?;
        if !hit {
            return Err(BackendError::new(
                BackendErrorCode::ActionRequiresPhysicalInput,
                format!(
                    "the pointer would miss macOS window {} at ({}, {}), so physical input was not sent",
                    window.window_id, point.0, point.1
                ),
            ));
        }
        if matches!(
            input,
            PhysicalInput::Move { .. }
                | PhysicalInput::Drag { .. }
                | PhysicalInput::Click {
                    button: MouseButton::Right,
                    ..
                }
        ) {
            let attached = current
                .scopes
                .get(&window.window_id)
                .and_then(|scope| scope.attached.as_ref())
                .map(|child| &child.surface);
            route = DeliveryRoute::HidGesture(ForegroundGesture::new(window, attached)?);
        }
    }
    Ok(Delivery { route, diagnostics })
}

/// Fallback for inputs without a process-targeted implementation.
const NO_PROCESS_ROUTE: &str = "no background route for this input (including unsupported Command or Control shortcuts and repeated secondary clicks)";

fn move_unavailable(window: &MacWindow) -> DiagnosticEntry {
    unavailable(
        window,
        "Pointer",
        "a posted mouse move does not reliably trigger hover in a covered window".to_string(),
    )
}

fn gesture_unavailable_reason(chromium_engine: bool, app_active: bool) -> Option<&'static str> {
    if !chromium_engine || app_active {
        Some("background gestures require an inactive Chromium or Electron application")
    } else {
        None
    }
}

/// Whether `pid` is the active application, whose front window the window
/// list marks as focused.
fn app_is_active(windows_front_to_back: &[MacWindow], pid: i32) -> bool {
    windows_front_to_back
        .iter()
        .any(|window| window.pid == pid && window.focused)
}

/// Adds why the process route was not taken to the error of a failed
/// fallback, so the reason is not lost with the diagnostics.
fn with_process_route_reason(
    mut error: BackendError,
    unavailable: &DiagnosticEntry,
) -> BackendError {
    if let Some(reason) = unavailable.details.as_deref() {
        error.message.push_str(&format!(
            "; posting the input to the window's process was not possible either: {reason}"
        ));
    }
    error
}

/// The process route for keyboard input to an unfocused `window`, or the
/// diagnostic for not taking it.
///
/// A process hands posted key events to its own key window, whichever window
/// the request named. `receives_keys` is whether Accessibility confirmed
/// `window` is that window; anything else, including a failed check, would
/// type into a different window of the same application.
fn keys_route(
    window: &MacWindow,
    receives_keys: Result<bool, BackendError>,
) -> Result<Delivery, DiagnosticEntry> {
    match receives_keys {
        Ok(true) => Ok(Delivery {
            route: DeliveryRoute::ProcessKeys(window.pid),
            diagnostics: vec![delivered(window, "Keyboard")],
        }),
        Ok(false) => Err(unavailable(
            window,
            "Keyboard",
            "the window is not the one its application sends key events to".to_string(),
        )),
        Err(error) => Err(unavailable(window, "Keyboard", error_details(&error))),
    }
}

/// The window-addressed route for a left click on an unfocused AppKit
/// `window`, or the diagnostic for not taking it.
///
/// The application acts on the click only while it believes it is active and
/// the window is key. `refusal` is why that sequence does not suit the window
/// or the control under the click.
fn click_route(
    window: &MacWindow,
    refusal: Result<Option<&'static str>, BackendError>,
) -> Result<Delivery, DiagnosticEntry> {
    match refusal {
        Ok(None) => Ok(click_delivery(window, Activation::Primed)),
        Ok(Some(reason)) => Err(unavailable(window, "Pointer", reason.to_string())),
        Err(error) => Err(unavailable(window, "Pointer", error_details(&error))),
    }
}

fn click_delivery(window: &MacWindow, activation: Activation) -> Delivery {
    Delivery {
        route: DeliveryRoute::WindowClick {
            address: WindowAddress {
                pid: window.pid,
                window_id: window.window_id,
                origin: (window.bounds.x, window.bounds.y),
            },
            activation,
        },
        diagnostics: vec![delivered(window, "Pointer")],
    }
}

fn delivered(window: &MacWindow, kind: &str) -> DiagnosticEntry {
    DiagnosticEntry {
        code: PROCESS_TARGETED_INPUT.to_string(),
        message: format!(
            "{kind} input for macOS window {} was posted to pid {} without requesting foreground activation",
            window.window_id, window.pid
        ),
        details: None,
    }
}

fn unavailable(window: &MacWindow, kind: &str, details: String) -> DiagnosticEntry {
    DiagnosticEntry {
        code: PROCESS_TARGETED_INPUT_UNAVAILABLE.to_string(),
        message: format!(
            "{kind} input for macOS window {} could not be posted in the background (pid {}), so the window is brought to the front",
            window.window_id, window.pid
        ),
        details: Some(details),
    }
}

fn error_details(error: &BackendError) -> String {
    format!("{}: {}", error.code, error.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::desktop_rect;

    fn window() -> MacWindow {
        MacWindow {
            window_id: 30,
            pid: 7,
            owner_name: "App".to_string(),
            bundle_id: None,
            executable: None,
            title: None,
            bounds: desktop_rect(100.0, 50.0, 400.0, 300.0),
            layer: 0,
            on_screen: true,
            focused: false,
            z_index: 1,
        }
    }

    fn ax_error() -> BackendError {
        BackendError::new(
            BackendErrorCode::AccessibilityCoverageLimited,
            "no Accessibility window matches",
        )
    }

    #[test]
    fn focus_changes_cancel_unaddressed_input() {
        let hid = DeliveryRoute::Hid;
        assert!(hid.accepts_focus(Some(1), Some(1)));
        assert!(!hid.accepts_focus(Some(1), Some(2)));
        assert!(!hid.accepts_focus(None, None));
        let keys = DeliveryRoute::ProcessKeys(1);
        assert!(keys.accepts_focus(Some(1), Some(2)));
        assert!(!keys.accepts_focus(None, Some(1)));
    }

    #[test]
    fn the_key_window_of_an_unfocused_application_takes_the_process_route() {
        let delivery = keys_route(&window(), Ok(true)).unwrap();

        assert_eq!(delivery.route, DeliveryRoute::ProcessKeys(7));
        assert_eq!(delivery.diagnostics.len(), 1);
        assert_eq!(delivery.diagnostics[0].code, PROCESS_TARGETED_INPUT);
        assert!(delivery.diagnostics[0].message.contains("window 30"));
    }

    #[test]
    fn another_window_of_the_application_is_brought_to_the_front_instead() {
        let diagnostic = keys_route(&window(), Ok(false)).unwrap_err();

        assert_eq!(diagnostic.code, PROCESS_TARGETED_INPUT_UNAVAILABLE);
        assert!(diagnostic.message.contains("pid 7"));
        assert!(diagnostic.message.contains("in the background"));
        assert!(diagnostic.details.unwrap().contains("not the one"));
    }

    #[test]
    fn a_failed_fallback_keeps_the_reason_the_process_route_was_refused() {
        let focus_error = || {
            BackendError::new(
                BackendErrorCode::ActionRequiresPhysicalInput,
                "macOS window 30 could not be brought to the front",
            )
        };
        let unavailable = keys_route(&window(), Ok(false)).unwrap_err();

        let error = with_process_route_reason(focus_error(), &unavailable);
        assert_eq!(
            error.code,
            BackendErrorCode::ActionRequiresPhysicalInput.as_str()
        );
        assert!(error.message.contains("could not be brought to the front"));
        assert!(error.message.contains("not the one its application"));
    }

    #[test]
    fn an_application_is_active_when_one_of_its_windows_is_focused() {
        let back = window();
        let front = MacWindow {
            window_id: 31,
            focused: true,
            z_index: 0,
            ..window()
        };
        let other = MacWindow {
            pid: 8,
            ..front.clone()
        };

        assert!(app_is_active(&[front, back.clone()], 7));
        assert!(!app_is_active(&[other, back], 7));
    }

    #[test]
    fn input_without_a_process_route_reports_the_foreground_fallback() {
        let diagnostic = unavailable(&window(), "Input", NO_PROCESS_ROUTE.to_string());

        assert_eq!(diagnostic.code, PROCESS_TARGETED_INPUT_UNAVAILABLE);
        assert!(diagnostic.message.contains("brought to the front"));
        assert!(diagnostic.details.unwrap().contains("Command or Control"));
    }

    #[test]
    fn an_unconfirmed_key_window_is_brought_to_the_front_instead() {
        let diagnostic = keys_route(&window(), Err(ax_error())).unwrap_err();

        assert_eq!(diagnostic.code, PROCESS_TARGETED_INPUT_UNAVAILABLE);
        let details = diagnostic.details.unwrap();
        assert!(details.contains("AccessibilityCoverageLimited"));
        assert!(details.contains("no Accessibility window matches"));
    }

    #[test]
    fn an_appkit_window_takes_a_primed_click_addressed_to_it() {
        let delivery = click_route(&window(), Ok(None)).unwrap();

        assert_eq!(
            delivery.route,
            DeliveryRoute::WindowClick {
                address: WindowAddress {
                    pid: 7,
                    window_id: 30,
                    origin: (100.0, 50.0),
                },
                activation: Activation::Primed,
            }
        );
        assert_eq!(delivery.diagnostics[0].code, PROCESS_TARGETED_INPUT);
        assert!(delivery.diagnostics[0].message.starts_with("Pointer input"));
    }

    #[test]
    fn a_refused_background_click_is_brought_to_the_front_instead() {
        let none = click_route(&window(), Ok(Some("it opens a menu"))).unwrap_err();
        assert_eq!(none.code, PROCESS_TARGETED_INPUT_UNAVAILABLE);
        assert!(none.message.starts_with("Pointer input"));
        assert!(none.details.unwrap().contains("opens a menu"));

        let failed = click_route(&window(), Err(ax_error())).unwrap_err();
        assert_eq!(failed.code, PROCESS_TARGETED_INPUT_UNAVAILABLE);
        assert!(
            failed
                .details
                .unwrap()
                .contains("AccessibilityCoverageLimited")
        );
    }

    #[test]
    fn covered_hover_and_appkit_gestures_stay_on_the_foreground_path() {
        let hover = move_unavailable(&window());
        assert_eq!(hover.code, PROCESS_TARGETED_INPUT_UNAVAILABLE);
        assert!(hover.message.starts_with("Pointer input"));
        assert!(hover.details.unwrap().contains("hover"));

        assert!(gesture_unavailable_reason(false, false).is_some());
        assert!(gesture_unavailable_reason(false, true).is_some());
        assert!(gesture_unavailable_reason(true, true).is_some());
        assert_eq!(gesture_unavailable_reason(true, false), None);

        let appkit = unavailable(
            &window(),
            "Pointer",
            gesture_unavailable_reason(false, false)
                .unwrap()
                .to_string(),
        );
        assert_eq!(appkit.code, PROCESS_TARGETED_INPUT_UNAVAILABLE);
        assert!(appkit.details.unwrap().contains("Chromium or Electron"));
    }
}
