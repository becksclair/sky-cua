//! Cross-window delivery never falls back to a single-window action.
use super::*;
use crate::{
    input,
    windows::cross_drag::{Identity, Point, Route},
};

fn stale() -> BackendError {
    BackendError::new(
        BackendErrorCode::SnapshotStale,
        "macOS drag requires two visible, unchanged windows and a clear path",
    )
}

async fn endpoint(
    ax: &AxRuntime,
    shot: &AppStateSnapshot,
    pixel: Point,
) -> Result<(Identity, Point), BackendError> {
    let capture = shot.capture.as_ref().ok_or_else(stale)?;
    let mapping = crate::coords::CaptureGeometry::from_capture(capture)?.ok_or_else(stale)?;
    let owner = shot.focused_app.as_ref().ok_or_else(stale)?;
    let id = owner
        .window_handle
        .as_ref()
        .and_then(|id| id.parse().ok())
        .ok_or_else(stale)?;
    if capture.capture_scope != CaptureScope::Window
        || !capture.pixel_size.as_ref().is_some_and(|s| {
            (0.0..f64::from(s.width)).contains(&pixel.0)
                && (0.0..f64::from(s.height)).contains(&pixel.1)
        })
    {
        return Err(stale());
    }
    let at = mapping.stream_to_desktop(pixel);
    let identity = ax.drag_endpoint(&shot.snapshot_id, id, at).await?;
    if Some(identity.process.pid) != owner.pid
        || capture.logical_rect.as_ref() != Some(&identity.window.bounds)
        || capture.source_logical_rect.as_ref() != Some(&identity.window.bounds)
        || !identity.maps(at, capture.display.as_ref().ok_or_else(stale)?)
    {
        return Err(stale());
    }
    Ok((identity, at))
}

pub(super) async fn dispatch(
    backend: &MacosDesktopBackend,
    source: AppStateSnapshot,
    start: Point,
    destination: AppStateSnapshot,
    end: Point,
) -> Result<ActionOutcome, BackendError> {
    let ax = &backend.ax;
    let validate = || async {
        let (source, from) = endpoint(ax, &source, start).await?;
        let (destination, to) = endpoint(ax, &destination, end).await?;
        Ok::<_, BackendError>(Route {
            source,
            from,
            destination,
            to,
        })
    };
    let route = validate().await?;
    if !permissions::status().post_event {
        return Err(permissions::missing_permission_error(Permission::PostEvent));
    }
    let inventory = ax.windows().await;
    if !route.current(false, false) {
        return Err(stale());
    }
    let foreground = windows::front_process_pid();
    let order = windows::application_window_order();
    let mut outcome = actions::success(
        "Posted a physical macOS drag and moved the pointer to the destination. Drop unverified. Observe both windows.",
    );
    if !inventory
        .rows
        .iter()
        .any(|w| w.focused && w.window_id == route.source.window.window_id)
    {
        let report =
            focus::focus_window(ax, &backend.order, &route.source.window, &inventory.rows).await?;
        outcome.diagnostics = report.diagnostics();
        if !report.focused {
            return Err(stale());
        }
        outcome.diagnostics.push(DiagnosticEntry {
            code: "DragSourceActivated".into(),
            message: "Activated the source application and requested a window raise.".into(),
            details: None,
        });
    }
    let route = validate().await?;
    let turn = cua::Turn::current().expect("cross-window drag runs inside a turn");
    let (cancel, _request) = tokio::sync::oneshot::channel::<()>();
    let ax = ax.clone();
    tokio::task::spawn_blocking(move || {
        let check = |dragging| {
            if cancel.is_closed() || turn.cancelled() || !route.current(true, dragging) {
                return Err(stale());
            }
            Ok(())
        };
        let hover = || {
            tokio::runtime::Handle::current().block_on(async {
                endpoint(&ax, &source, start).await?;
                endpoint(&ax, &destination, end).await?;
                Ok(())
            })
        };
        turn.begin_write()?;
        input::cross_drag::post(&route, check, hover)
    })
    .await
    .map_err(join_error)??;
    let current = windows::front_process_pid();
    let focus = match (foreground, current) {
        (Some(a), Some(b)) if a == b => "unchanged",
        (Some(_), Some(_)) => "changed",
        _ => "unknown",
    };
    let after = windows::application_window_order();
    let stacking = if order.is_empty() || after.is_empty() {
        "unknown"
    } else if order == after {
        "unchanged"
    } else {
        "changed"
    };
    outcome.diagnostics.push(DiagnosticEntry {
        code:"DragDesktopState".into(),
        message:format!("Foreground {focus}, application window order {stacking} between samples. Pointer movement was required."),
        details:None,
    });
    Ok(outcome)
}
