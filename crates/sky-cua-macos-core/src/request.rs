//! What an action request asks for, before any backend acts on it.

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionRequest, CoordinateSpace, RectF};

use crate::coords::{action_point_to_desktop, desktop_rect};

/// Wheel units per notch in the shared action contract (`delta_y`, and one
/// notch per page), the same unit the Windows and Linux backends use.
const WHEEL_UNITS_PER_NOTCH: f64 = 120.0;

/// Wheel lines one notch scrolls (the Windows default the shared contract's
/// notch unit was defined against).
const LINES_PER_NOTCH: f64 = 3.0;

/// The `CGWindowID` the request's snapshot targeted, from its focused app's
/// `window_handle`.
pub fn request_window_id(request: &ActionRequest) -> Option<u32> {
    request
        .resolved_focused_app
        .as_ref()
        .and_then(|app| app.window_handle.as_deref())
        .and_then(parse_window_handle)
}

/// Parses a `CGWindowID` written in decimal (the contract `window_id` form)
/// or as `0x`-prefixed hexadecimal.
pub fn parse_window_handle(value: &str) -> Option<u32> {
    let value = value.trim();
    match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => value.parse().ok(),
    }
}

pub fn element_desktop_rect(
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

pub fn to_desktop(request: &ActionRequest, point: (f64, f64)) -> Result<(f64, f64), BackendError> {
    action_point_to_desktop(point, request.resolved_capture.as_ref())
}

/// Scroll deltas for `input::scroll`, from `delta_x`/`delta_y` (wheel units;
/// positive `delta_y` scrolls up and positive `delta_x` scrolls right, as on
/// the other backends) or from `direction` plus `pages` (one notch per page,
/// default one page, default direction down).
pub fn scroll_deltas(request: &ActionRequest) -> Result<(i32, i32), BackendError> {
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

pub fn parse_keys(request: &ActionRequest) -> Result<Vec<String>, BackendError> {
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
mod tests {
    use super::*;

    #[test]
    fn parses_decimal_and_hex_window_handles() {
        assert_eq!(parse_window_handle("1234"), Some(1234));
        assert_eq!(parse_window_handle(" 0x4d2 "), Some(1234));
        assert_eq!(parse_window_handle("hwnd:0x10"), None);
        assert_eq!(parse_window_handle(""), None);
    }
}
