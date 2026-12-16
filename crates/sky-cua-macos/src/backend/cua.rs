//! Adapt a daemon-owned AppShot to the same guarded routes as desktop MCP.
//! The AX lanes and CGEvent worker outlive individual async polls, so both
//! need the turn's cancellation signal. Once a write might have occurred,
//! cancellation can no longer mean "nothing happened".
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use serde_json::json;
use sky_cua_platform::model::{
    ActionName, CoordinateSpace, CuaBackendRequest, CuaBackendResponse, CuaCancellation,
    CuaMouseButton, MacEffectOutcome, MacEffectReceipt, MacOperation,
};

use super::effects::Writer;
use super::*;

tokio::task_local! {
    static TURN: Turn;
}

#[derive(Clone, Default)]
pub(crate) struct Turn {
    pub(crate) cancellation: CuaCancellation,
    started: Arc<AtomicBool>,
    writer: Writer,
    // JS turns pin both endpoints to a snapshot and supply their own
    // deadline. Desktop MCP keeps the ordinary drag and typing policies.
    pub(crate) js: bool,
    pub(crate) background_only: bool,
}

/// Whether an answer says that the action did what was asked. An unknown
/// effect is also returned as `Ok`.
pub(crate) trait Answer {
    fn succeeded(&self) -> bool;
}

impl Answer for ActionOutcome {
    fn succeeded(&self) -> bool {
        self.success
    }
}

impl Answer for MacEffectReceipt {
    fn succeeded(&self) -> bool {
        self.outcome == MacEffectOutcome::Verified
    }
}

#[cfg(test)]
impl Answer for () {
    fn succeeded(&self) -> bool {
        true
    }
}

impl Turn {
    pub(super) fn desktop(
        cancellation: CuaCancellation,
        background_only: bool,
        writer: Writer,
    ) -> Self {
        Self {
            cancellation,
            background_only,
            writer,
            ..Default::default()
        }
    }

    pub(crate) async fn run<T: Answer>(
        cancellation: CuaCancellation,
        writer: Writer,
        work: impl Future<Output = Result<T, BackendError>>,
    ) -> Result<T, BackendError> {
        Self {
            cancellation,
            writer,
            js: true,
            ..Default::default()
        }
        .scope(work)
        .await
    }

    pub(super) async fn scope<T: Answer>(
        self,
        work: impl Future<Output = Result<T, BackendError>>,
    ) -> Result<T, BackendError> {
        self.check()?;
        let result = TURN.scope(self.clone(), work).await;
        self.check()?;
        if result.as_ref().is_ok_and(Answer::succeeded) {
            self.writer.finish();
        }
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
            return Err(BackendError {
                code: if self.js {
                    BackendErrorCode::InvalidRequest.as_str()
                } else {
                    "Cancelled"
                },
                message: "CUA turn cancelled before dispatch".into(),
            });
        }
        Ok(())
    }

    /// Call just before a write to an application.
    pub(crate) fn begin_write(&self) -> Result<(), BackendError> {
        self.check()?;
        self.writer.sending();
        self.started.store(true, Ordering::SeqCst);
        self.check()
    }

    /// Call after reading back what the last write changed.
    pub(crate) fn confirm_effect(&self) {
        self.writer.confirm();
    }

    /// Runs work that may still refuse before it posts its first event.
    pub(super) fn post<T>(
        &self,
        work: impl FnOnce() -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        self.check()?;
        self.started.store(true, Ordering::SeqCst);
        self.check()?;
        self.writer.posting(work)
    }
}

/// Stop ordinary typing in time to return the outcome within the MCP
/// client's 60 s service read timeout.
const TYPING_BUDGET: Duration = Duration::from_secs(45);

/// Every ordinary call checks the recipient between segments, even when
/// it follows the current focus. JS turns supply their own deadline.
fn uses_typing_budget(turn: Option<&Turn>) -> bool {
    !turn.is_some_and(|turn| turn.js)
}

pub(super) fn check_text_length(text: &str) -> Result<(), BackendError> {
    crate::input::ensure_text_fits(text, uses_typing_budget(Turn::current().as_ref()))
}

/// Confirm typed text still goes to the observed window on the chosen route.
/// Called only from the blocking input worker. A JS turn is re-entered so the
/// AX lane enforces the same snapshot frame and cancellation as at entry.
pub(super) fn recheck_text(
    turn: Option<&Turn>,
    ax: &crate::ax::AxRuntime,
    request: &ActionRequest,
    route: super::delivery::DeliveryRoute,
    elapsed: Duration,
    mut probe: crate::ax::KeyboardProbe,
) -> Result<crate::ax::KeyboardRecipient, BackendError> {
    if let Some(previous) = probe.untracked_end() {
        return Ok(previous);
    }
    let runtime = tokio::runtime::Handle::current();
    let chord = if request.action == ActionName::PressKey {
        Some(super::actions::parse_keys(request)?)
    } else {
        None
    };
    let validate = ax.keyboard_recipient(request, chord.as_deref(), probe);
    if uses_typing_budget(turn) && elapsed >= TYPING_BUDGET {
        return Err(BackendError::new(
            BackendErrorCode::DesktopRequestDeadlineExceeded,
            "macOS typing took too long",
        ));
    }
    let recipient = match turn {
        Some(turn) => {
            turn.check()?;
            runtime.block_on(TURN.scope(turn.clone(), validate))
        }
        None => runtime.block_on(validate),
    }?;
    if !route.accepts_focus(Some(recipient.pid), crate::windows::front_process_pid()) {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "macOS key window changed during typing",
        ));
    }
    Ok(recipient)
}

fn invalid(message: &'static str) -> BackendError {
    BackendError::new(BackendErrorCode::InvalidRequest, message)
}

pub(super) async fn execute(
    backend: &MacosDesktopBackend,
    request: CuaBackendRequest,
    cancellation: CuaCancellation,
) -> Result<CuaBackendResponse, BackendError> {
    if let CuaBackendRequest::DragBetween {
        source,
        from,
        destination,
        to,
    } = request
    {
        let apps = [
            source.focused_app.as_ref(),
            destination.focused_app.as_ref(),
        ];
        let writer = backend.observations.effects.writer(apps);
        let outcome = Turn::run(
            cancellation,
            writer,
            super::cross_drag::dispatch(backend, *source, from, *destination, to),
        )
        .await?;
        return Ok(CuaBackendResponse::Window(Box::new(
            backend.report_raises(outcome),
        )));
    }
    let CuaBackendRequest::Window {
        operation,
        effect,
        background_only,
        snapshot,
    } = request
    else {
        return Err(invalid("macOS requires an exact window AppShot"));
    };
    let writer = backend
        .observations
        .effects
        .writer([snapshot.focused_app.as_ref()]);
    if let Some((effect, deadline)) = effect {
        if background_only {
            return Err(ax::background_unavailable(
                "Verified indexed actions require foreground delivery",
            ));
        }
        let (index, action) = match operation {
            MacOperation::Press { element_index } => (element_index, ax::IndexedAction::Press),
            MacOperation::PerformAction {
                element_index,
                action,
            } => (element_index, ax::IndexedAction::Perform(action)),
            _ => return Err(invalid("Expected effects require press or perform_action")),
        };
        let window = snapshot
            .focused_app
            .as_ref()
            .and_then(|app| app.window_handle.as_deref())
            .and_then(|id| id.parse().ok())
            .filter(|id| *id != 0)
            .ok_or_else(|| invalid("Missing effect window"))?;
        let receipt = Turn::run(
            cancellation,
            writer,
            backend.ax.indexed_action_with_effect(
                &snapshot, window, index, action, &effect, None, deadline,
            ),
        )
        .await?;
        let mut outcome = actions::success("Verified the requested Accessibility transition.");
        if !receipt.succeeded() {
            outcome.success = false;
            outcome.code = "SKY_CUA_ACTION_OUTCOME_UNKNOWN".into();
            outcome.message =
                "Effect not established after possible input. Observe again without retrying."
                    .into();
        }
        return Ok(CuaBackendResponse::Effect(
            Box::new(backend.report_raises(outcome)),
            receipt,
        ));
    }
    let outcome = Turn::run(
        cancellation,
        writer,
        dispatch(backend, operation, *snapshot, background_only),
    )
    .await?;
    // Activation and set_value bypass execute_action. Report any earlier
    // raises on these successful turns too.
    Ok(CuaBackendResponse::Window(Box::new(
        backend.report_raises(outcome),
    )))
}

async fn dispatch(
    backend: &MacosDesktopBackend,
    operation: MacOperation,
    snapshot: AppStateSnapshot,
    background_only: bool,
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
    let indexed = match operation {
        MacOperation::Press { element_index } => Some((element_index, ax::IndexedAction::Press)),
        MacOperation::PerformAction {
            element_index,
            action,
        } => Some((element_index, ax::IndexedAction::Perform(action))),
        MacOperation::SelectText {
            element_index,
            offset,
            length,
        } => Some((element_index, ax::IndexedAction::Select { offset, length })),
        _ => None,
    };
    if let Some((index, action)) = indexed {
        if background_only {
            return Err(ax::background_unavailable(
                "Indexed Accessibility actions have no verified background-only route",
            ));
        }
        // Never enter the physical input planner, including on an expired reference.
        return backend
            .ax
            .indexed_action(&snapshot, window_id, index, action)
            .await;
    }
    if background_only {
        if matches!(operation, MacOperation::ActivateWindow {}) {
            return Err(ax::background_unavailable(
                "Activation requires foreground input",
            ));
        }
        let pane = if let MacOperation::Scroll { x, y, .. } = &operation {
            let web = backend
                .ax
                .chromium_snapshot(&snapshot.snapshot_id, window_id)?;
            Some(scroll_pane(&snapshot, (*x, *y), web)?)
        } else {
            None
        };
        let mut request = window_action(operation, snapshot)?;
        request.resolved_element = request.resolved_element.or(pane);
        return backend.background_action(&request).await;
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
        let report =
            focus::focus_window(&backend.ax, &backend.order, window, &inventory.rows).await?;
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
        if request.resolved_element.as_ref().is_some_and(|node| {
            node.text.is_some() && !node.semantic_actions.iter().any(|name| name == "set_value")
        }) {
            return Err(BackendError::new(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "The observed editor did not offer set_value",
            ));
        }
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

// Resolve strict image coordinates against the original AppShot. Ordinary
// coordinate scrolling keeps its existing wheel behavior.
pub(super) fn scroll_pane(
    snapshot: &AppStateSnapshot,
    pixels: (f64, f64),
    web: bool,
) -> Result<sky_cua_platform::model::ElementNode, BackendError> {
    let capture = snapshot.capture.as_ref();
    let named_region = |node: &&sky_cua_platform::model::ElementNode| {
        if node.role != "group" || node.name.as_ref().is_none_or(|name| name.trim().is_empty()) {
            return false;
        }
        let mut current = node.parent_index;
        for _ in 0..32 {
            let Some(parent) = current.and_then(|i| snapshot.elements.get(i)) else {
                return false;
            };
            if parent.role == "document" {
                return true;
            }
            current = parent.parent_index;
        }
        false
    };
    // The engine of the observed window selects the eligible role.
    // Overlapping named regions, including nested ones, are ambiguous.
    let mut found = None;
    for node in snapshot.elements.iter().filter(|n| {
        if web {
            named_region(n)
        } else {
            n.role == "pane"
        }
    }) {
        let Some(bounds) = &node.bounds else { continue };
        let rect = match bounds.space {
            CoordinateSpace::DesktopLogical => crate::coords::element_bounds(bounds, capture)?,
            CoordinateSpace::StreamPixels => bounds.clone(),
            CoordinateSpace::StreamLogical => {
                return Err(ax::background_unavailable(
                    "Cannot map a logical stream to the captured window image",
                ));
            }
        };
        let (x, y) = pixels;
        if x >= rect.x
            && x < rect.right()
            && y >= rect.y
            && y < rect.bottom()
            && found.replace(node).is_some()
        {
            return Err(ax::background_unavailable(
                "Overlapping scroll areas at that point",
            ));
        }
    }
    if let Some(node) = found {
        return Ok(node.clone());
    }
    Err(ax::background_unavailable(
        "No observed scroll pane or named web region at that point",
    ))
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
        MacOperation::Press { .. }
        | MacOperation::PerformAction { .. }
        | MacOperation::SelectText { .. } => {
            return Err(invalid(
                "indexed actions require the Accessibility dispatcher",
            ));
        }
        MacOperation::DragBetween { .. } => return Err(invalid("missing paired observations")),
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

#[cfg(test)]
mod tests {
    use super::super::delivery::DeliveryRoute;
    use super::*;

    fn target() -> (
        sky_cua_platform::process::darwin::ProcessGeneration,
        sky_cua_platform::model::FocusedApp,
    ) {
        let pid = std::process::id();
        let app = serde_json::from_value(serde_json::json!({
            "app_id": "test", "name": "test", "pid": pid, "window_handle": "1",
        }));
        let owner = sky_cua_platform::process::darwin::process_generation(pid);
        (owner.unwrap(), app.unwrap())
    }

    #[tokio::test]
    async fn only_a_successful_turn_with_a_readback_settles_its_write() {
        use super::super::effects::Effects;
        use crate::capture::preview;

        let (owner, app) = target();
        // Write, read back, cancel and fail, then what stays pending without
        // and with a later preview frame.
        for (write, confirm, cancel, fail, pending) in [
            (false, false, false, true, [false, false]),
            (false, false, true, false, [false, false]),
            (true, true, false, false, [false, false]),
            (true, false, false, false, [false, true]),
            (true, false, true, false, [true, true]),
            (true, true, false, true, [true, true]),
            (true, true, true, false, [true, true]),
        ] {
            let effects = Effects::default();
            let cancellation = CuaCancellation::new();
            let turn = Turn::desktop(cancellation.clone(), false, effects.writer([Some(&app)]));
            let result = turn
                .scope(async {
                    let turn = Turn::current().unwrap();
                    if write {
                        turn.begin_write()?;
                    }
                    if confirm {
                        turn.confirm_effect();
                    }
                    if cancel {
                        cancellation.cancel();
                    }
                    if fail { Err(invalid("failed")) } else { Ok(()) }
                })
                .await;
            assert_eq!(result.is_err(), cancel || fail);
            let later = preview::clock() + std::time::Duration::from_secs(60);
            let state = || [None, Some(later)].map(|frame| effects.pending(owner, frame));
            assert_eq!(state(), pending, "{write} {confirm} {cancel} {fail}");

            // The caller may still lose the answer. That changes no evidence.
            cancellation.cancel();
            assert_eq!(state(), pending, "{write} {confirm} {cancel} {fail}");
        }
    }

    #[tokio::test]
    async fn only_a_verified_receipt_settles_its_own_write() {
        use super::super::effects::Effects;
        use crate::capture::preview;
        use MacEffectOutcome::*;

        let (owner, app) = target();
        for outcome in [
            Verified,
            AlreadyAtBoundary,
            Refused,
            Pending,
            Unknown,
            NoPredicate,
        ] {
            for write in [true, false] {
                let effects = Effects::default();
                // An ordinary press that returned, but read nothing back.
                Turn::run(
                    CuaCancellation::new(),
                    effects.writer([Some(&app)]),
                    async { Turn::current().unwrap().begin_write() },
                )
                .await
                .unwrap();

                let receipt = Turn::run(
                    CuaCancellation::new(),
                    effects.writer([Some(&app)]),
                    async {
                        let turn = Turn::current().unwrap();
                        if write {
                            turn.begin_write()?;
                        }
                        // Even a matching read does not count on its own.
                        turn.confirm_effect();
                        Ok(MacEffectReceipt {
                            outcome,
                            possible_write: write,
                            revision: 1,
                            reads: 1,
                            fallback_reads: 0,
                        })
                    },
                )
                .await;
                assert_eq!(receipt.unwrap().outcome, outcome);
                let later = preview::clock() + std::time::Duration::from_secs(60);
                assert_eq!(
                    [None, Some(later)].map(|frame| effects.pending(owner, frame)),
                    match (write, outcome) {
                        (false, _) => [false, true],
                        (true, Verified) => [false, false],
                        (true, _) => [true, true],
                    },
                    "{outcome:?} {write}"
                );
            }
        }
    }

    #[test]
    fn desktop_cancellation_before_the_first_write_matches_the_queue() {
        let cancel = CuaCancellation::new();
        let turn = Turn::desktop(cancel.clone(), false, Writer::default());
        cancel.cancel();
        assert_eq!(turn.begin_write().unwrap_err().code, "Cancelled");
    }

    #[test]
    fn desktop_typing_keeps_the_recipient_check_and_budget_with_or_without_cancellation() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let ax = crate::ax::AxRuntime::new();
        let mut request = ActionRequest {
            action: ActionName::TypeText,
            appshot_id: None,
            snapshot_id: Some("gone".to_string()),
            element_index: None,
            arguments: json!({"text": "\nk"}),
            resolved_element: None,
            resolved_target_element: None,
            resolved_capture: None,
            resolved_focused_app: None,
            environment: None,
        };
        assert_eq!(
            recheck_text(
                None,
                &ax,
                &request,
                DeliveryRoute::Hid,
                TYPING_BUDGET,
                Default::default()
            )
            .unwrap_err()
            .code,
            BackendErrorCode::DesktopRequestDeadlineExceeded.as_str()
        );

        // With no initial measurements there is no post-write probe.
        // An expired budget would reject an actual check, as above.
        let end = crate::ax::KeyboardProbe {
            previous: Some(crate::ax::KeyboardRecipient::untracked()),
            check: crate::input::TextCheck::PlainEnd(3),
        };
        assert_eq!(
            recheck_text(None, &ax, &request, DeliveryRoute::Hid, TYPING_BUDGET, end)
                .unwrap()
                .pid,
            7
        );

        request.resolved_focused_app = Some(sky_cua_platform::model::FocusedApp {
            app_id: "app".to_string(),
            name: "App".to_string(),
            pid: Some(7),
            desktop_file_id: None,
            app_user_model_id: None,
            window_handle: Some("30".to_string()),
            toolkit_guess: None,
            window_title: None,
            display: None,
        });
        let desktop = Turn::desktop(CuaCancellation::new(), false, Writer::default());
        runtime
            .block_on(desktop.clone().scope(async {
                assert_eq!(
                    check_text_length(&"\n".repeat(1_001)).unwrap_err().code,
                    "InvalidRequest"
                );
                Ok(())
            }))
            .unwrap();

        for turn in [None, Some(&desktop)] {
            for route in [DeliveryRoute::Hid, DeliveryRoute::ProcessKeys(7)] {
                let refusal = |elapsed| {
                    recheck_text(turn, &ax, &request, route, elapsed, Default::default())
                        .unwrap_err()
                        .code
                };
                let expired = BackendErrorCode::DesktopRequestDeadlineExceeded.as_str();
                // The window can no longer be confirmed.
                assert_ne!(refusal(Duration::ZERO), expired);
                assert_eq!(refusal(TYPING_BUDGET), expired);
            }
        }
    }
}
