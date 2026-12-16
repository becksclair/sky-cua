//! Action argument parsing and physical CGEvent execution.
//!
//! Parsing is pure: `plan_action` turns an `ActionRequest` into a
//! `PhysicalInput` with every point already in desktop points, using the same
//! argument names and defaults as the other desktop backends. `perform` posts
//! the events on the route `delivery` chose and is synchronous, so callers
//! run it on a blocking thread.

use std::time::Duration;

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{
    ActionName, ActionOutcome, ActionRequest, CoordinateSpace, ElementNode, RectF,
};

use super::cua;
use super::delivery::DeliveryRoute;
use crate::coords::{action_point_to_desktop, desktop_rect};
use crate::input::window_events::Gesture;
use crate::input::{self, Route, window_events};
use crate::types::MouseButton;

/// Wheel units per notch in the shared action contract (`delta_y`, and one
/// notch per page), the same unit the Windows and Linux backends use.
const WHEEL_UNITS_PER_NOTCH: f64 = 120.0;

/// Wheel lines one notch scrolls (the Windows default the shared contract's
/// notch unit was defined against).
const LINES_PER_NOTCH: f64 = 3.0;

/// Pause after the focusing click of a `set_value` fallback, so the target
/// has taken key focus before select-all is sent (the Linux fallback waits
/// the same).
const FOCUS_CLICK_SETTLE: Duration = Duration::from_millis(40);

pub(super) const SELECT_ALL: &str = "Cmd+A";

/// One physical input operation with every point in desktop points.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum PhysicalInput {
    Move {
        at: (f64, f64),
    },
    Click {
        at: (f64, f64),
        button: MouseButton,
        count: u32,
    },
    /// Deltas use the `input::scroll` sign convention.
    Scroll {
        at: Option<(f64, f64)>,
        delta_x: i32,
        delta_y: i32,
    },
    Drag {
        from: (f64, f64),
        to: (f64, f64),
    },
    TypeText(String),
    PressKeys(Vec<String>),
    /// Select-all followed by typing the value. `at` is clicked first so the
    /// target holds key focus; `None` replaces the content of whatever
    /// already holds it.
    SetValue {
        at: Option<(f64, f64)>,
        value: String,
    },
}

impl PhysicalInput {
    pub(super) fn uses_keyboard(&self) -> bool {
        matches!(
            self,
            Self::TypeText(_) | Self::PressKeys(_) | Self::SetValue { .. }
        )
    }

    /// Where the input starts. A drag can end outside the source window.
    pub(super) fn snapshot_point(&self) -> Option<(f64, f64)> {
        match self {
            Self::Move { at } | Self::Click { at, .. } => Some(*at),
            Self::Drag { from, .. } => Some(*from),
            Self::Scroll { at, .. } | Self::SetValue { at, .. } => *at,
            Self::TypeText(_) | Self::PressKeys(_) => None,
        }
    }

    /// How the input can reach its window while another application stays
    /// active. Reject an unparseable chord before anything is focused.
    pub(super) fn background(&self) -> Result<Background, BackendError> {
        Ok(match self {
            Self::TypeText(_) => Background::Keys,
            Self::PressKeys(keys) if input::chord_reaches_inactive_application(keys)? => {
                Background::Keys
            }
            Self::Click {
                button: MouseButton::Left,
                ..
            } => Background::LeftClick,
            Self::Click {
                at,
                button: MouseButton::Right,
                count: 1,
            } => Background::Gesture(Gesture::Secondary(*at)),
            Self::Move { .. } => Background::Move,
            Self::Drag { from, to } => Background::Gesture(Gesture::Drag {
                from: *from,
                to: *to,
            }),
            Self::PressKeys(_)
            | Self::Click { .. }
            | Self::Scroll { .. }
            | Self::SetValue { .. } => Background::None,
        })
    }
}

/// The kind of delivery that leaves the user's frontmost application alone,
/// if the input has one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Background {
    /// Key events posted to the window's process.
    Keys,
    /// A click addressed to the window.
    LeftClick,
    Gesture(Gesture),
    Move,
    /// The window has to be brought to the front.
    None,
}

/// What physical input can do for one request.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ActionPlan {
    Physical(PhysicalInput),
    /// The action is a semantic primitive with no physical equivalent.
    RequiresAccessibility,
}

pub(super) fn plan_action(request: &ActionRequest) -> Result<ActionPlan, BackendError> {
    let input = match request.action {
        ActionName::FocusElement
        | ActionName::ActivateElement
        | ActionName::SelectElement
        | ActionName::ExpandElement
        | ActionName::CollapseElement
        | ActionName::ToggleElement
        | ActionName::PerformAction => return Ok(ActionPlan::RequiresAccessibility),
        ActionName::Click => PhysicalInput::Click {
            at: desktop_action_point(request)?,
            button: mouse_button(request)?,
            count: click_count(request),
        },
        ActionName::Move => PhysicalInput::Move {
            at: desktop_action_point(request)?,
        },
        ActionName::PerformSecondaryAction => PhysicalInput::Click {
            at: desktop_action_point(request)?,
            button: MouseButton::Right,
            count: 1,
        },
        ActionName::Scroll => {
            let (delta_x, delta_y) = scroll_deltas(request)?;
            PhysicalInput::Scroll {
                at: optional_action_point(request)?,
                delta_x,
                delta_y,
            }
        }
        ActionName::Drag => PhysicalInput::Drag {
            from: desktop_drag_from_point(request)?,
            to: desktop_target_point(request)?,
        },
        ActionName::TypeText => {
            let text = required_text_arg(request, "text", "type_text requires text")?;
            cua::check_text_length(text)?;
            PhysicalInput::TypeText(text.to_owned())
        }
        ActionName::PressKey => PhysicalInput::PressKeys(parse_keys(request)?),
        ActionName::SetValue => {
            if let Some(element) = request.resolved_element.as_ref()
                && !accepts_typed_value(element)
            {
                return Err(BackendError::new(
                    BackendErrorCode::ActionUnsupportedForEnvironment,
                    format!(
                        "set_value was not performed through Accessibility and has no physical fallback for this {} element, which is not an editable text field; observe again if its value should be settable",
                        element.role
                    ),
                ));
            }
            let value = required_text_arg(request, "value", "set_value requires value")?;
            cua::check_text_length(value)?;
            PhysicalInput::SetValue {
                value: value.to_owned(),
                at: optional_action_point(request)?,
            }
        }
    };
    Ok(ActionPlan::Physical(input))
}

/// Whether clicking `element` and typing can stand in for a value write.
///
/// The physical `set_value` fallback clicks its target, selects all, and
/// types. On anything but a text field the click is the control's own
/// action (it presses the button, opens the pop-up menu) or takes no key
/// focus (a label), and the typing lands in whatever held key focus. Text
/// readback is present exactly on text fields, text areas, combo boxes, and
/// search fields; the shared `text` and `combo_box` roles also cover static
/// labels and pop-up buttons, so the role is not the test. A field whose
/// value Accessibility reports as not settable is flagged `readonly` and is
/// not typed into either.
fn accepts_typed_value(element: &ElementNode) -> bool {
    element.supports_editable_text
        || (element.text.is_some() && !element.state_flags.iter().any(|flag| flag == "readonly"))
}

/// Posts `input` through CGEvent on the route `delivery` chose for it. A
/// route that does not apply to the input is the HID tap. Blocks; run on a
/// blocking thread.
pub(super) fn perform(
    input: PhysicalInput,
    route: DeliveryRoute,
    cancelled: impl Fn() -> bool,
    recheck_text: impl Fn(input::TextCheck) -> Result<Option<i32>, BackendError>,
    sent: &std::cell::Cell<bool>,
) -> Result<ActionOutcome, BackendError> {
    if cancelled() {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "input cancelled before dispatch",
        ));
    }
    let validate = |check| recheck_text(check).map(drop);
    let check_focus = || validate(input::TextCheck::Recipient);
    let check_target = |points: &[_], travel| {
        if let DeliveryRoute::HidGesture(target) = route
            && !target.current(points, travel)
        {
            return Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "the macOS gesture path is obstructed or its target changed, observe again",
            ));
        }
        Ok(())
    };
    let keys = match route {
        DeliveryRoute::WindowGesture(target) => {
            target.post(cancelled, sent)?;
            return Ok(success(
                "Window gesture posted. Effect unverified. Observe before further input.",
            ));
        }
        DeliveryRoute::ProcessKeys(pid) => Route::Process(pid),
        DeliveryRoute::Hid | DeliveryRoute::HidGesture(_) | DeliveryRoute::WindowClick { .. } => {
            Route::HidTap
        }
    };
    let interrupted = |at| check_target(&[at], (0., 0.)).is_err() || cancelled();
    match input {
        PhysicalInput::Move { at: (x, y) } => {
            check_target(&[(x, y)], (0., 0.))?;
            input::move_pointer(x, y, || interrupted((x, y)))?;
            Ok(success(
                "Physical pointer move posted. Hover unverified. Observe before further input.",
            ))
        }
        PhysicalInput::Click {
            at,
            button: MouseButton::Left,
            count,
        } if let DeliveryRoute::WindowClick {
            address,
            activation,
        } = route =>
        {
            window_events::click(&address, activation, at, count, &cancelled, sent)?;
            Ok(success("CGEvent click completed."))
        }
        PhysicalInput::Click {
            at: (x, y),
            button,
            count,
        } => {
            check_target(&[(x, y)], (0., 0.))?;
            input::click(x, y, button, count, &|| interrupted((x, y)))?;
            Ok(success(match button {
                MouseButton::Left => "CGEvent click completed",
                MouseButton::Right => {
                    "Physical secondary click posted. Menu unverified. Observe before further input."
                }
            }))
        }
        PhysicalInput::Scroll {
            at,
            delta_x,
            delta_y,
        } => {
            input::scroll(at, delta_x, delta_y, &cancelled)?;
            Ok(success("CGEvent scroll completed"))
        }
        PhysicalInput::Drag { from, to } => {
            input::drag(from, to, check_target, &cancelled)?;
            Ok(success(
                "Physical drag posted. Drop unverified. Observe before further input.",
            ))
        }
        PhysicalInput::TypeText(text) => {
            input::type_text(keys, &text, &cancelled, recheck_text)?;
            Ok(success(
                "CGEvent text posted. Check the result before further input.",
            ))
        }
        PhysicalInput::PressKeys(chord) => {
            input::press_keys_checked(keys, &chord, &cancelled, check_focus)?;
            Ok(success(
                "CGEvent key sequence posted. Effect unverified. Observe before further input.",
            ))
        }
        PhysicalInput::SetValue { at, value } => {
            if let Some((x, y)) = at {
                input::check_keyboard()?;
                input::click(x, y, MouseButton::Left, 1, &cancelled)?;
                std::thread::sleep(FOCUS_CLICK_SETTLE);
            }
            let proof = input::requires_edit_proof(&value);
            let before_select = || {
                if proof {
                    validate(input::TextCheck::Start)
                } else {
                    check_focus()
                }
            };
            input::press_keys_checked(
                Route::HidTap,
                &[SELECT_ALL.into()],
                &cancelled,
                before_select,
            )
            .map_err(|error| {
                if at.is_some() {
                    BackendError::new(
                        BackendErrorCode::CuaActionOutcomeUnknown,
                        "Replacement interrupted after the focus click. Observe again.",
                    )
                } else {
                    error
                }
            })?;
            let replace = if value.is_empty() {
                // Typing nothing would leave the old content selected.
                input::press_keys_checked(
                    Route::HidTap,
                    &["Backspace".to_string()],
                    &cancelled,
                    check_focus,
                )
            } else {
                input::type_text(Route::HidTap, &value, &cancelled, |check| {
                    // Select All may still be queued. Its pending selection
                    // cannot be used as the baseline of a plain insertion.
                    match check {
                        input::TextCheck::PlainStart => check_focus().map(|()| None),
                        input::TextCheck::PlainEnd(_) => Ok(None),
                        input::TextCheck::Start => recheck_text(input::TextCheck::Replace),
                        other => recheck_text(other),
                    }
                })
            };
            replace.map_err(|_| {
                BackendError::new(
                    BackendErrorCode::CuaActionOutcomeUnknown,
                    "Replacement interrupted after select-all. Observe again.",
                )
            })?;
            let mut outcome =
                success("macOS used CGEvent focus/select-all/type fallback for set_value");
            outcome.diagnostics.push(
                BackendError::new(
                    BackendErrorCode::AccessibilityCoverageLimited,
                    "Accessibility value setting was unavailable; physical fallback was used",
                )
                .diagnostic(),
            );
            Ok(outcome)
        }
    }
}

pub(super) fn success(message: &str) -> ActionOutcome {
    ActionOutcome {
        success: true,
        message: message.to_string(),
        code: "Completed".to_string(),
        diagnostics: Vec::new(),
        agent_cursor: None,
    }
}

/// True for the actions an AX semantic attempt could have handled, so a
/// physical fallback for them is worth a diagnostic.
pub(super) fn has_semantic_equivalent(action: &ActionName) -> bool {
    matches!(
        action,
        ActionName::Click
            | ActionName::FocusElement
            | ActionName::ActivateElement
            | ActionName::SelectElement
            | ActionName::ExpandElement
            | ActionName::CollapseElement
            | ActionName::ToggleElement
            | ActionName::SetValue
    )
}

fn required_text_arg<'a>(
    request: &'a ActionRequest,
    name: &str,
    message: &str,
) -> Result<&'a str, BackendError> {
    request
        .arguments
        .get(name)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| BackendError::new(BackendErrorCode::InvalidRequest, message))
}

/// The desktop-point action point of a resolved element: the center of the
/// part of it that is visible in the snapshot's capture.
///
/// Bounds tagged `DesktopLogical` are already desktop points. Map pixel
/// bounds back through the same capture that projected the AX tree.
fn element_desktop_center(
    request: &ActionRequest,
    element: Option<&ElementNode>,
) -> Option<Result<(f64, f64), BackendError>> {
    let bounds = element?.bounds.as_ref()?;
    Some(element_desktop_rect(request, bounds).and_then(|rect| visible_center(request, &rect)))
}

pub(crate) fn element_desktop_rect(
    request: &ActionRequest,
    bounds: &RectF,
) -> Result<RectF, BackendError> {
    if bounds.space == CoordinateSpace::DesktopLogical {
        return Ok(bounds.clone());
    }
    let (x, y) = to_desktop(request, (bounds.x, bounds.y))?;
    let (right, bottom) = to_desktop(request, (bounds.right(), bounds.bottom()))?;
    Ok(desktop_rect(x, y, right - x, bottom - y))
}

/// Clips an element rectangle to the captured area before taking its center.
///
/// AX reports the full frame of a scrolled view (a text view's frame is its
/// whole document), so the raw center can lie far outside the window or the
/// screen. An element with no visible part is an error, never a click on
/// whatever happens to be at that point.
fn visible_center(request: &ActionRequest, rect: &RectF) -> Result<(f64, f64), BackendError> {
    let center = |rect: &RectF| (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let Some(visible) = request
        .resolved_capture
        .as_ref()
        .and_then(|capture| capture.logical_rect.as_ref())
        .filter(|visible| visible.space == CoordinateSpace::DesktopLogical && visible.area() > 0.0)
    else {
        return Ok(center(rect));
    };
    if let Some(clipped) = rect.intersection(visible) {
        return Ok(center(&clipped));
    }
    // A zero-area element has no intersection rectangle; its point still counts.
    let (x, y) = center(rect);
    if x >= visible.x && x <= visible.right() && y >= visible.y && y <= visible.bottom() {
        return Ok((x, y));
    }
    Err(BackendError::new(
        BackendErrorCode::InvalidRequest,
        "the target element lies outside the visible area of its window; scroll it into view and observe again",
    ))
}

fn required_f64(request: &ActionRequest, name: &str, message: &str) -> Result<f64, BackendError> {
    request
        .arguments
        .get(name)
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| BackendError::new(BackendErrorCode::InvalidRequest, message))
}

fn point_from_fields(
    arguments: &serde_json::Value,
    x_field: &str,
    y_field: &str,
) -> Option<(f64, f64)> {
    let x = arguments.get(x_field).and_then(serde_json::Value::as_f64)?;
    let y = arguments.get(y_field).and_then(serde_json::Value::as_f64)?;
    Some((x, y))
}

fn to_desktop(request: &ActionRequest, point: (f64, f64)) -> Result<(f64, f64), BackendError> {
    action_point_to_desktop(point, request.resolved_capture.as_ref())
}

/// The action point in desktop points: the resolved element's center, else
/// `x`/`y` in the snapshot's coordinate space.
pub(super) fn desktop_action_point(request: &ActionRequest) -> Result<(f64, f64), BackendError> {
    if let Some(center) = element_desktop_center(request, request.resolved_element.as_ref()) {
        return center;
    }
    let point = (
        required_f64(request, "x", "action requires x or element_index")?,
        required_f64(request, "y", "action requires y or element_index")?,
    );
    to_desktop(request, point)
}

/// The action point of a request that names one (a resolved element, or
/// `x`/`y`), else `None`. A named target that cannot be resolved to a point,
/// including an element that reports no bounds, is an error: the input never
/// falls back to wherever the pointer or the key focus happens to be.
fn optional_action_point(request: &ActionRequest) -> Result<Option<(f64, f64)>, BackendError> {
    let element = request.resolved_element.as_ref();
    let names_point = ["x", "y"].iter().any(|field| {
        request
            .arguments
            .get(field)
            .is_some_and(|value| !value.is_null())
    });
    if element.is_some_and(|element| element.bounds.is_none()) && !names_point {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "the target element reports no bounds, so there is no point to act at; give x and y or observe again",
        ));
    }
    if element.is_some() || names_point {
        desktop_action_point(request).map(Some)
    } else {
        Ok(None)
    }
}

fn desktop_drag_from_point(request: &ActionRequest) -> Result<(f64, f64), BackendError> {
    match point_from_fields(&request.arguments, "from_x", "from_y") {
        Some(point) => to_desktop(request, point),
        None => desktop_action_point(request),
    }
}

fn desktop_target_point(request: &ActionRequest) -> Result<(f64, f64), BackendError> {
    if let Some(center) = element_desktop_center(request, request.resolved_target_element.as_ref())
    {
        return center;
    }
    let point = (
        required_f64(request, "to_x", "drag requires to_x or to_element_index")?,
        required_f64(request, "to_y", "drag requires to_y or to_element_index")?,
    );
    to_desktop(request, point)
}

fn mouse_button(request: &ActionRequest) -> Result<MouseButton, BackendError> {
    match request
        .arguments
        .get("mouse_button")
        .and_then(serde_json::Value::as_str)
    {
        None | Some("left" | "l") => Ok(MouseButton::Left),
        Some("right" | "r") => Ok(MouseButton::Right),
        Some(other) => Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            format!("macOS physical input does not support mouse_button {other}"),
        )),
    }
}

fn click_count(request: &ActionRequest) -> u32 {
    request
        .arguments
        .get("click_count")
        .and_then(serde_json::Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
        .unwrap_or(1)
        .max(1)
}

/// Scroll deltas for `input::scroll`, from `delta_x`/`delta_y` (wheel units;
/// positive `delta_y` scrolls up and positive `delta_x` scrolls right, as on
/// the other backends) or from `direction` plus `pages` (one notch per page,
/// default one page, default direction down).
pub(crate) fn scroll_deltas(request: &ActionRequest) -> Result<(i32, i32), BackendError> {
    let arguments = &request.arguments;
    let explicit_x = arguments.get("delta_x").and_then(serde_json::Value::as_f64);
    let explicit_y = arguments.get("delta_y").and_then(serde_json::Value::as_f64);
    if explicit_x.is_some() || explicit_y.is_some() {
        return Ok((
            wheel_units_to_lines(explicit_x.unwrap_or(0.0)).saturating_neg(),
            wheel_units_to_lines(explicit_y.unwrap_or(0.0)),
        ));
    }
    let pages = arguments
        .get("pages")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(1.0)
        .max(1.0);
    let units = WHEEL_UNITS_PER_NOTCH * pages;
    match arguments
        .get("direction")
        .and_then(serde_json::Value::as_str)
    {
        Some("up" | "u") => Ok((0, wheel_units_to_lines(units))),
        Some("down" | "d") | None => Ok((0, wheel_units_to_lines(-units))),
        Some("left" | "l") => Ok((wheel_units_to_lines(units), 0)),
        Some("right" | "r") => Ok((wheel_units_to_lines(-units), 0)),
        Some(direction) => Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            format!("unsupported scroll direction: {direction}"),
        )),
    }
}

/// Converts contract wheel units to `input::scroll` lines. `input::scroll`
/// moves content down for positive `delta_y` and right for positive
/// `delta_x` (the CGEvent wheel convention), so a positive (upward) wheel
/// delta keeps its sign. A non-zero delta always moves at least one line.
fn wheel_units_to_lines(units: f64) -> i32 {
    if units == 0.0 || !units.is_finite() {
        return 0;
    }
    let lines = (units / WHEEL_UNITS_PER_NOTCH * LINES_PER_NOTCH).round();
    let lines = if lines == 0.0 { units.signum() } else { lines };
    lines.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

pub(crate) fn parse_keys(request: &ActionRequest) -> Result<Vec<String>, BackendError> {
    let keys = if let Some(key) = request
        .arguments
        .get("key")
        .and_then(serde_json::Value::as_str)
    {
        key.split('+').map(|part| part.trim().to_string()).collect()
    } else if let Some(keys) = request
        .arguments
        .get("keys")
        .and_then(serde_json::Value::as_array)
    {
        keys.iter()
            .filter_map(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>()
    } else {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "press_key requires key or keys",
        ));
    };
    if keys.is_empty() {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "press_key requires at least one key",
        ));
    }
    Ok(keys)
}

#[cfg(test)]
mod tests;
