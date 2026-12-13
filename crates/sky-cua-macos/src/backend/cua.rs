//! Adapt a daemon-owned AppShot to the same guarded routes as desktop MCP.
//! The AX lanes and CGEvent worker outlive individual async polls, so both
//! need the turn's cancellation signal. Once a write might have occurred,
//! cancellation can no longer mean "nothing happened".
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::json;
use sky_cua_platform::model::{
    ActionName, CuaBackendRequest, CuaBackendResponse, CuaCancellation, CuaMouseButton,
    MacOperation,
};

use super::*;

tokio::task_local! {
    static TURN: Turn;
}

#[derive(Clone, Default)]
pub(crate) struct Turn {
    cancellation: CuaCancellation,
    started: Arc<AtomicBool>,
}

impl Turn {
    pub(crate) async fn run<T>(
        cancellation: CuaCancellation,
        work: impl Future<Output = Result<T, BackendError>>,
    ) -> Result<T, BackendError> {
        let turn = Self {
            cancellation,
            ..Default::default()
        };
        turn.check()?;
        let result = TURN.scope(turn.clone(), work).await;
        turn.check()?;
        result
    }

    pub(crate) fn current() -> Option<Self> {
        TURN.try_with(Clone::clone).ok()
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    fn check(&self) -> Result<(), BackendError> {
        if self.cancelled() {
            if self.started.load(Ordering::SeqCst) {
                return Err(BackendError::new(
                    BackendErrorCode::CuaActionOutcomeUnknown,
                    "macOS input was interrupted after dispatch began; observe again",
                ));
            }
            return Err(BackendError::new(
                BackendErrorCode::InvalidRequest,
                "CUA turn cancelled before dispatch",
            ));
        }
        Ok(())
    }

    /// Called only from the blocking input worker. Re-enter the turn so the
    /// AX lane enforces the same snapshot frame and cancellation as at entry.
    pub(super) fn recheck_text(
        &self,
        ax: &crate::ax::AxRuntime,
        request: &ActionRequest,
        route: super::delivery::DeliveryRoute,
    ) -> Result<(), BackendError> {
        self.check()?;
        let key_pid = tokio::runtime::Handle::current()
            .block_on(TURN.scope(self.clone(), ax.validate_action(request, None, None, None)))?;
        if !route.accepts_focus(key_pid, crate::windows::front_process_pid()) {
            return Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "macOS key window changed during typing",
            ));
        }
        Ok(())
    }

    pub(crate) fn begin_write(&self) -> Result<(), BackendError> {
        self.check()?;
        self.started.store(true, Ordering::SeqCst);
        self.check()
    }
}

fn invalid(message: &'static str) -> BackendError {
    BackendError::new(BackendErrorCode::InvalidRequest, message)
}

pub(super) async fn execute(
    backend: &MacosDesktopBackend,
    request: CuaBackendRequest,
    cancellation: CuaCancellation,
) -> Result<CuaBackendResponse, BackendError> {
    let CuaBackendRequest::Window {
        operation,
        snapshot,
    } = request
    else {
        return Err(invalid("macOS requires an exact window AppShot"));
    };
    let outcome = Turn::run(cancellation, dispatch(backend, operation, *snapshot)).await?;
    Ok(CuaBackendResponse::Window(Box::new(outcome)))
}

async fn dispatch(
    backend: &MacosDesktopBackend,
    operation: MacOperation,
    snapshot: AppStateSnapshot,
) -> Result<ActionOutcome, BackendError> {
    let app = snapshot
        .focused_app
        .as_ref()
        .ok_or_else(|| invalid("missing AppShot owner"))?;
    let window_id = app
        .window_handle
        .as_deref()
        .and_then(|id| id.parse::<u32>().ok())
        .filter(|id| *id != 0)
        .ok_or_else(|| invalid("missing AppShot window"))?;
    if !permissions::status().accessibility {
        return Err(permissions::missing_permission_error(
            Permission::Accessibility,
        ));
    }
    if matches!(operation, MacOperation::ActivateWindow {}) {
        let inventory = backend.ax.windows().await;
        let window = inventory
            .rows
            .iter()
            .find(|w| w.window_id == window_id && Some(w.pid as u32) == app.pid)
            .ok_or_else(|| {
                BackendError::new(
                    BackendErrorCode::SnapshotStale,
                    "activation target changed owner or disappeared",
                )
            })?;
        backend
            .ax
            .validate_activation(&snapshot.snapshot_id, window_id)
            .await?;
        let report = focus::focus_window(&backend.ax, window, &inventory.rows).await?;
        if !report.focused {
            return Err(BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "macOS did not confirm focus after activation",
            ));
        }
        let mut outcome = actions::success("macOS confirmed the requested window has focus.");
        outcome.diagnostics = report.diagnostics();
        return Ok(outcome);
    }
    let request = window_action(operation, snapshot)?;
    // An AX write must never turn into selection and typing in a different
    // responder when its reference expires or the attribute isn't settable.
    if request.action == ActionName::SetValue {
        return backend
            .ax
            .try_semantic_action(&request)
            .await?
            .ok_or_else(|| {
                BackendError::new(
                    BackendErrorCode::ActionUnsupportedForEnvironment,
                    "set_value requires a live, writable Accessibility element",
                )
            });
    }
    backend.execute_action(request).await
}

pub(super) fn window_action(
    operation: MacOperation,
    snapshot: AppStateSnapshot,
) -> Result<ActionRequest, BackendError> {
    let capture = snapshot
        .capture
        .as_ref()
        .ok_or_else(|| invalid("missing Mac capture"))?;
    let point = |x: f64, y: f64| {
        if capture.capture_scope != CaptureScope::Window
            || crate::coords::CaptureGeometry::from_capture(capture)?.is_none()
            || !capture.pixel_size.as_ref().is_some_and(|size| {
                (0.0..f64::from(size.width)).contains(&x)
                    && (0.0..f64::from(size.height)).contains(&y)
            })
        {
            return Err(invalid(
                "coordinates must be inside the captured window image",
            ));
        }
        Ok(())
    };
    let mut resolved_element = None;
    let (action, arguments) = match operation {
        MacOperation::ActivateWindow {} => return Err(invalid("activation is not input")),
        MacOperation::Click {
            x,
            y,
            mouse_button,
            click_count,
        } => {
            point(x, y)?;
            let button = mouse_button.unwrap_or(CuaMouseButton::Left).canonical();
            if button == CuaMouseButton::Middle || !(1..=3).contains(&click_count.unwrap_or(1)) {
                return Err(invalid(
                    "use the left or right button and one to three clicks",
                ));
            }
            (
                ActionName::Click,
                json!({"x":x, "y":y, "mouse_button":button, "click_count":click_count.unwrap_or(1)}),
            )
        }
        MacOperation::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
        } => {
            point(from_x, from_y)?;
            point(to_x, to_y)?;
            (
                ActionName::Drag,
                json!({"from_x":from_x,"from_y":from_y,"to_x":to_x,"to_y":to_y}),
            )
        }
        MacOperation::Move { x, y } => {
            point(x, y)?;
            (ActionName::Move, json!({"x":x,"y":y}))
        }
        MacOperation::Scroll { x, y, direction } => {
            point(x, y)?;
            (
                ActionName::Scroll,
                json!({"x":x,"y":y,"direction":direction}),
            )
        }
        MacOperation::PressKey { key } if key.trim().is_empty() => {
            return Err(invalid("missing key"));
        }
        MacOperation::TypeText { text } if text.is_empty() => return Err(invalid("missing text")),
        MacOperation::PressKey { key } => (ActionName::PressKey, json!({"key":key})),
        MacOperation::TypeText { text } => (ActionName::TypeText, json!({"text":text})),
        MacOperation::SetValue {
            element_index,
            value,
        } => {
            let element = snapshot
                .elements
                .get(element_index)
                .filter(|e| e.element_index == element_index)
                .ok_or_else(|| invalid("element_index is not in the captured window"))?;
            resolved_element = Some(element.clone());
            (ActionName::SetValue, json!({"value":value}))
        }
    };
    Ok(ActionRequest {
        action,
        appshot_id: None,
        snapshot_id: Some(snapshot.snapshot_id),
        element_index: resolved_element.as_ref().map(|e| e.element_index),
        arguments,
        resolved_element,
        resolved_target_element: None,
        resolved_capture: snapshot.capture,
        resolved_focused_app: snapshot.focused_app,
        environment: Some(snapshot.environment),
    })
}
