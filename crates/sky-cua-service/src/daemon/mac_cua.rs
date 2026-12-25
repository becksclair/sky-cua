//! macOS JavaScript input is window-scoped. The daemon, never the caller,
//! supplies the native backend with its capture transform and AX objects.
use sky_cua_platform::effect_trace::{Event as Mark, record};
use sky_cua_platform::model::{
    AppShotCaptureFlags, CuaBackendRequest, MacCompactMapOptions, MacEffect, MacOperation,
    MacWindowTarget,
};

use super::*;

pub(super) enum PendingAction {
    Desktop(CuaActionRequest),
    Window {
        background_only: bool,
        window: MacWindowTarget,
        snapshot_id: String,
        operation: MacOperation,
        effect: Option<MacEffect>,
        post_action_sleep_ms: u32,
    },
}

impl PendingAction {
    pub(super) fn response(
        &self,
        context: &CuaRequestContext,
        result: CuaBackendResponse,
    ) -> ServiceResponse {
        match (self, result) {
            (Self::Desktop(request), CuaBackendResponse::Action) => cua_action_response(request),
            (
                Self::Window {
                    snapshot_id,
                    effect: Some(_),
                    ..
                },
                CuaBackendResponse::Effect(outcome, effect),
            ) if effect.consistent_with(&outcome) => ServiceResponse::MacAction {
                session_id: context.session_id.clone(),
                turn_id: context.turn_id.clone(),
                snapshot_id: snapshot_id.clone(),
                outcome,
                effect: Some(effect),
            },
            (
                Self::Window {
                    snapshot_id,
                    effect: None,
                    ..
                },
                CuaBackendResponse::Window(outcome),
            ) => ServiceResponse::MacAction {
                session_id: context.session_id.clone(),
                turn_id: context.turn_id.clone(),
                snapshot_id: snapshot_id.clone(),
                outcome,
                effect: None,
            },
            _ => cua_error_response(
                "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                "unexpected response after CUA dispatch",
                Some(context),
                Some("never"),
            ),
        }
    }
}

pub(super) fn unsupported(context: &CuaRequestContext) -> ServiceResponse {
    cua_error_response(
        "SKY_CUA_TARGET_UNAVAILABLE",
        "macOS window input is unavailable on this service",
        Some(context),
        Some("never"),
    )
}

fn valid_target(target: &MacWindowTarget) -> bool {
    (1..=i32::MAX as u32).contains(&target.pid)
        && target
            .window_id
            .parse::<u32>()
            .is_ok_and(|id| id > 0 && id.to_string() == target.window_id)
}

impl ServiceDaemon {
    pub(super) async fn capture_mac_appshot(
        &self,
        context: CuaRequestContext,
        request_id: String,
        target: Option<MacWindowTarget>,
        frontmost: bool,
        flags: AppShotCaptureFlags,
        cancellation: CuaCancellation,
    ) -> ServiceResponse {
        if !self.backend.supports_mac_cua() {
            return unsupported(&context);
        }
        if let Err(message) = context.validate() {
            return cua_error_response(
                "SKY_CUA_INVALID_CONTEXT",
                message,
                Some(&context),
                Some("never"),
            );
        }
        if target.as_ref().is_some_and(|t| !valid_target(t)) || context.appshot_id.is_some() {
            return cua_error_response(
                "SKY_CUA_INVALID_ARGUMENT",
                "a Mac capture requires a valid target or frontmost, without an AppShot ID",
                Some(&context),
                Some("never"),
            );
        }
        let target = target.map(|t| WindowTarget {
            window_id: Some(t.window_id),
            pid: Some(t.pid),
            ..Default::default()
        });
        let (turn, _lane) = match self.enter_turn(&context, cancellation).await {
            Ok(active) => active,
            Err(error) => return *error,
        };
        // Finish restoring the overlay even if the caller cancelled mid-read.
        let deadline = turn
            .deadline
            .min(tokio::time::Instant::now() + self.desktop_request_deadline);
        let capture = self
            .prepare_appshot_until(
                request_id,
                target,
                frontmost,
                flags,
                deadline,
                &turn.cancellation,
            )
            .await;
        if turn.cancellation.is_cancelled() {
            return cua_error_response(
                "SKY_CUA_TURN_CANCELLED",
                "capture cancelled",
                Some(&context),
                Some("never"),
            );
        }
        if tokio::time::Instant::now() >= turn.deadline {
            return cua_error_response(
                "SKY_CUA_DEADLINE_EXCEEDED",
                "capture deadline expired",
                Some(&context),
                Some("never"),
            );
        }
        let mut prepared = match capture {
            Ok(prepared) => prepared,
            Err(error) => {
                return cua_error_response(
                    error.code,
                    error.message,
                    Some(&context),
                    Some("never"),
                );
            }
        };
        let Some(shot) = prepared.result.appshot.as_mut() else {
            return error_response("Internal", "missing desktop AppShot");
        };
        // request_id is a caller-chosen correlation label and may be reused.
        shot.appshot_id = sky_cua_platform::snapshot::new_snapshot_id();
        shot.action_snapshot.session_id = Some(context.session_id);
        let envelope = (**shot).clone();
        let result = self.publish_appshot(prepared).await;
        self.snapshots.lock().await.store_appshot(envelope);
        ServiceResponse::AppShotCapture {
            result: Box::new(result),
        }
    }

    pub(super) async fn handle_mac_compact_map(
        &self,
        context: CuaRequestContext,
        target: Option<MacWindowTarget>,
        frontmost: bool,
        options: MacCompactMapOptions,
        cancellation: CuaCancellation,
    ) -> ServiceResponse {
        if !self.backend.supports_mac_cua() {
            return cua_error_response(
                "SKY_CUA_TARGET_UNAVAILABLE",
                "macOS compact control maps are unavailable on this service",
                Some(&context),
                Some("never"),
            );
        }
        if let Err(message) = context.validate() {
            return cua_error_response(
                "SKY_CUA_INVALID_CONTEXT",
                message,
                Some(&context),
                Some("never"),
            );
        }
        if context.appshot_id.is_some()
            || target.is_some() == frontmost
            || target.as_ref().is_some_and(|t| !valid_target(t))
        {
            return cua_error_response(
                "SKY_CUA_INVALID_ARGUMENT",
                "a compact map requires either an exact target window or frontmost: true, without an AppShot ID",
                Some(&context),
                Some("never"),
            );
        }
        if let Err(message) = options.validate() {
            return cua_error_response(
                "SKY_CUA_INVALID_ARGUMENT",
                message,
                Some(&context),
                Some("never"),
            );
        }
        let (turn, _lane) = match self.enter_turn(&context, cancellation).await {
            Ok(active) => active,
            Err(error) => return *error,
        };
        let deadline = turn
            .deadline
            .min(tokio::time::Instant::now() + self.desktop_request_deadline);
        let pull = tokio::select! {
            biased;
            () = turn.cancellation.cancelled() => {
                return cua_error_response(
                    "SKY_CUA_TURN_CANCELLED",
                    "compact map request cancelled",
                    Some(&context),
                    Some("never"),
                );
            }
            () = tokio::time::sleep_until(deadline) => {
                return cua_error_response(
                    "SKY_CUA_DEADLINE_EXCEEDED",
                    "compact map request deadline expired",
                    Some(&context),
                    Some("never"),
                );
            }
            result = self.backend.mac_compact_map(
                &context.session_id,
                target.as_ref(),
                frontmost,
                &options,
            ) => result,
        };
        match pull {
            Ok((window, update, ax_round_trips)) => ServiceResponse::MacCompactMap {
                session_id: context.session_id,
                turn_id: context.turn_id,
                window,
                update: Box::new(update),
                ax_round_trips,
            },
            Err(error) => {
                cua_error_response(error.code, error.message, Some(&context), Some("never"))
            }
        }
    }

    pub(super) async fn handle_mac_menu(
        &self,
        context: CuaRequestContext,
        window: MacWindowTarget,
        snapshot_id: String,
        cancellation: CuaCancellation,
    ) -> ServiceResponse {
        if !self.backend.supports_mac_cua() {
            return unsupported(&context);
        }
        let refuse =
            |code, message: &str| cua_error_response(code, message, Some(&context), Some("never"));
        if let Err(message) = context.validate() {
            return refuse("SKY_CUA_INVALID_CONTEXT", message);
        }
        let (turn, _lane) = match self.enter_turn(&context, cancellation).await {
            Ok(active) => active,
            Err(error) => return *error,
        };
        let deadline = turn
            .deadline
            .min(tokio::time::Instant::now() + self.desktop_request_deadline);
        let snapshot = {
            let snapshots = self.snapshots.lock().await;
            owned_snapshot(
                &snapshots,
                &context.session_id,
                context.appshot_id.as_deref(),
                &window,
                &snapshot_id,
            )
            // A press needs the newest observation, so a list for another is no use.
            .and_then(|snapshot| {
                snapshots
                    .is_latest(&snapshot_id)
                    .then(|| snapshot.clone())
                    .ok_or_else(|| {
                        BackendError::new(
                            BackendErrorCode::SnapshotStale,
                            "obtain the latest macOS AppShot",
                        )
                    })
            })
        };
        let read = async { self.backend.mac_menu(&snapshot?, &window).await };
        let menu = tokio::select! {
            biased;
            () = turn.cancellation.cancelled() => {
                return refuse("SKY_CUA_TURN_CANCELLED", "menu request cancelled");
            }
            () = tokio::time::sleep_until(deadline) => {
                return refuse("SKY_CUA_DEADLINE_EXCEEDED", "menu request deadline expired");
            }
            result = read => result,
        };
        match menu {
            Ok(menu) => ServiceResponse::MacMenu {
                session_id: context.session_id.clone(),
                turn_id: context.turn_id.clone(),
                snapshot_id,
                menu,
            },
            Err(error) => {
                cua_error_response(error.code, error.message, Some(&context), Some("never"))
            }
        }
    }

    /// Called only with the desktop lane held. A newer capture while queued
    /// invalidates this action even when both windows belong to the same PID.
    pub(super) async fn dispatch_cua(
        &self,
        context: &CuaRequestContext,
        action: &PendingAction,
        cancellation: CuaCancellation,
        deadline: std::time::Instant,
        superseded: Option<&CuaCancellation>,
    ) -> Result<CuaBackendResponse, BackendError> {
        record(0, Mark::Writer);
        let request = match action {
            PendingAction::Desktop(request) => CuaBackendRequest::Desktop(request.clone()),
            PendingAction::Window {
                background_only,
                window,
                snapshot_id,
                operation,
                effect,
                ..
            } => {
                if superseded.is_none() {
                    self.check_reserved(Some(&window.window_id))?;
                    if let MacOperation::DragBetween { destination, .. } = operation {
                        self.check_reserved(Some(&destination.window_id))?;
                    }
                }
                let request = window_request(
                    &mut *self.snapshots.lock().await,
                    context,
                    window,
                    snapshot_id,
                    operation,
                    *background_only,
                    effect.clone().map(|e| (e, deadline)),
                )?;
                self.check_observation(snapshot_id).await?;
                if let MacOperation::DragBetween { destination, .. } = operation {
                    self.check_observation(&destination.snapshot_id).await?;
                }
                if superseded.is_some_and(CuaCancellation::is_cancelled) {
                    return Err(BackendError::new(
                        BackendErrorCode::InvalidRequest,
                        "newer intent replaced this press before it was sent",
                    ));
                }
                request
            }
        };
        record(0, Mark::Validation);
        record(0, Mark::Dispatch);
        self.backend.execute_cua_action(request, cancellation).await
    }
}

fn window_request(
    snapshots: &mut SnapshotManager,
    context: &CuaRequestContext,
    window: &MacWindowTarget,
    snapshot_id: &str,
    operation: &MacOperation,
    background_only: bool,
    effect: Option<(MacEffect, std::time::Instant)>,
) -> Result<CuaBackendRequest, BackendError> {
    let source = owned_snapshot(
        snapshots,
        &context.session_id,
        context.appshot_id.as_deref(),
        window,
        snapshot_id,
    )?;
    if let Some((effect, _)) = &effect {
        if !matches!(
            operation,
            MacOperation::Press { .. } | MacOperation::PerformAction { .. }
        ) {
            return Err(BackendError::new(
                BackendErrorCode::InvalidRequest,
                "Expected effects require an indexed control action",
            ));
        }
        effect
            .validate()
            .map_err(|reason| BackendError::new(BackendErrorCode::InvalidRequest, reason))?;
    }
    let MacOperation::DragBetween {
        from_x,
        from_y,
        destination,
        to_x,
        to_y,
    } = operation
    else {
        if !snapshots.is_latest(snapshot_id) {
            return Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "obtain the latest macOS AppShot",
            ));
        }
        return Ok(CuaBackendRequest::Window {
            background_only,
            operation: operation.clone(),
            effect,
            snapshot: Box::new(source.clone()),
        });
    };
    let target = MacWindowTarget {
        pid: destination.pid,
        window_id: destination.window_id.clone(),
    };
    let dest = owned_snapshot(
        snapshots,
        &context.session_id,
        Some(&destination.appshot_id),
        &target,
        &destination.snapshot_id,
    )?;
    if window.pid == target.pid
        || window.window_id == target.window_id
        || !snapshots.owns_drag_pair(snapshot_id, &destination.snapshot_id)
    {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "observe distinct apps consecutively, source first, before every drag",
        ));
    }
    if background_only {
        return Err(BackendError::new(
            BackendErrorCode::BackgroundOnlyUnavailable,
            "Cross-window drag requires foreground pointer input.",
        ));
    }
    let request = CuaBackendRequest::DragBetween {
        source: Box::new(source.clone()),
        from: (*from_x, *from_y),
        destination: Box::new(dest.clone()),
        to: (*to_x, *to_y),
    };
    snapshots.consume_drag_pair();
    Ok(request)
}

pub(super) fn owned_snapshot<'a>(
    snapshots: &'a SnapshotManager,
    session: &str,
    appshot_id: Option<&str>,
    window: &MacWindowTarget,
    snapshot_id: &str,
) -> Result<&'a AppStateSnapshot, BackendError> {
    let stale = || {
        BackendError::new(
            BackendErrorCode::SnapshotStale,
            "obtain a current macOS AppShot for this session and exact window",
        )
    };
    let shot = appshot_id
        .and_then(|id| snapshots.appshot(id))
        .ok_or_else(stale)?;
    let snapshot = snapshots.get(snapshot_id).ok_or_else(stale)?;
    if !matches_owner(shot, session, window, snapshot) {
        return Err(stale());
    }
    Ok(snapshot)
}

pub(super) fn matches_owner(
    shot: &sky_cua_platform::model::AppShotEnvelope,
    session: &str,
    window: &MacWindowTarget,
    snapshot: &AppStateSnapshot,
) -> bool {
    valid_target(window)
        && shot.action_snapshot.session_id.as_deref() == Some(session)
        && shot.action_snapshot.snapshot_id == snapshot.snapshot_id
        && matches!(&shot.capture, AppShotCapture::Desktop { window_id, .. } if window_id == &window.window_id)
        && snapshot.focused_app.as_ref().is_some_and(|app| {
            app.pid == Some(window.pid) && app.window_handle.as_deref() == Some(&window.window_id)
        })
}
