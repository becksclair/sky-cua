use sky_cua_overlay_host::OverlayArrivalOutcome;
use sky_cua_platform::backend::ActionTargeting;
use sky_cua_platform::effect_trace::{Event as Mark, record};
use sky_cua_platform::model::{
    AppShotCapture, AppShotRejectionReason, AppShotRequired, AppShotTrigger,
};

use super::agent_cursor::{AgentCursorResponseKind, agent_cursor_status_response};
use super::capture_reuse::reuse_unchanged_capture;
use super::*;

#[cfg(not(test))]
const ACTION_VISUAL_ARRIVAL_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(test)]
const ACTION_VISUAL_ARRIVAL_TIMEOUT: Duration = Duration::from_millis(250);
#[cfg(not(test))]
const ACTION_VISUAL_REPLY_GRACE: Duration = Duration::from_millis(50);
#[cfg(test)]
const ACTION_VISUAL_REPLY_GRACE: Duration = Duration::from_millis(25);

impl ServiceDaemon {
    async fn cursor_command(
        &self,
        kind: AgentCursorResponseKind,
        operation: impl FnOnce(&mut OverlayController) -> AgentCursorStatus + Send + Sync + 'static,
    ) -> ServiceResponse {
        let status = if self.backend.supports_mac_cua() {
            self.overlay.command(&self.desktop_lane, operation).await
        } else {
            let _lane = self.desktop_lane.lock().await;
            operation(&mut *self.overlay.lock().await)
        };
        agent_cursor_status_response(status, kind)
    }

    pub(super) async fn handle_desktop_request(
        &self,
        request: ServiceRequest,
        peer: Option<CuaCancellation>,
    ) -> ServiceResponse {
        // A launch checks its policy first, then takes the lane with a bounded wait.
        if let ServiceRequest::LaunchInstalledApplication { bundle_id } = request {
            return self.handle_launch_installed_application(bundle_id).await;
        }
        match request {
            ServiceRequest::AgentCursorStatus => {
                return self
                    .cursor_command(AgentCursorResponseKind::Status, OverlayController::status)
                    .await;
            }
            ServiceRequest::SetAgentCursor { state } => {
                return self
                    .cursor_command(AgentCursorResponseKind::Set, move |c| c.set_state(state))
                    .await;
            }
            ServiceRequest::HideAgentCursor { reason } => {
                return self
                    .cursor_command(AgentCursorResponseKind::Hide, move |c| c.hide(reason))
                    .await;
            }
            ServiceRequest::ShowAgentCursor => {
                return self
                    .cursor_command(AgentCursorResponseKind::Show, OverlayController::show)
                    .await;
            }
            _ => {}
        }
        let desktop_lane = match &peer {
            Some(cancel) => {
                debug!("MCP input waiting for desktop lane");
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return error_response(
                        "Cancelled", "desktop input cancelled while queued",
                    ),
                    lane = self.desktop_lane.lock() => lane,
                }
            }
            None => self.desktop_lane.lock().await,
        };
        record(0, Mark::Queue);
        let background_only = matches!(
            &request,
            ServiceRequest::McpAction {
                background_only: true,
                ..
            }
        );
        match request {
            ServiceRequest::Health => unreachable!("health bypasses the desktop request lane"),
            ServiceRequest::MacAppShot { .. }
            | ServiceRequest::MacCompactMap { .. }
            | ServiceRequest::MacMenu { .. }
            | ServiceRequest::MacOperatorSession { .. }
            | ServiceRequest::MacGuidance { .. }
            | ServiceRequest::MacSequence { .. }
            | ServiceRequest::MacAction { .. }
            | ServiceRequest::LinuxAction { .. }
            | ServiceRequest::LinuxSequence { .. }
            | ServiceRequest::Click { .. }
            | ServiceRequest::Drag { .. }
            | ServiceRequest::GetScreenshot { .. }
            | ServiceRequest::Move { .. }
            | ServiceRequest::PressKey { .. }
            | ServiceRequest::Scroll { .. }
            | ServiceRequest::TypeText { .. }
            | ServiceRequest::CancelTurn { .. } => {
                unreachable!("CUA requests bypass the legacy desktop request lane")
            }
            ServiceRequest::Browser { .. } => {
                unreachable!("browser requests bypass the desktop request lane")
            }
            ServiceRequest::CancelBrowserOperation { .. }
            | ServiceRequest::BrowserClientDisconnected { .. } => {
                unreachable!("browser lifecycle requests bypass the desktop request lane")
            }
            ServiceRequest::Phone { .. } | ServiceRequest::PhoneDirectCreateEnrollment => {
                unreachable!("phone requests bypass the desktop request lane")
            }
            ServiceRequest::SessionPresence { action } => match action {
                SessionPresenceAction::Ensure(intent) => {
                    self.ensure_explicit_session_presence(intent).await
                }
                SessionPresenceAction::Release { relock } => {
                    self.release_explicit_session_presence(relock).await
                }
                SessionPresenceAction::Status => ServiceResponse::SessionPresence {
                    status: self.backend.session_presence_status().await,
                },
            },
            ServiceRequest::Doctor => {
                let deadline = tokio::time::Instant::now() + self.desktop_request_deadline;
                let mut report = match self
                    .with_desktop_deadline_until(deadline, self.backend.doctor())
                    .await
                {
                    Ok(report) => report,
                    Err(error) => return error_response(error.code, error.message),
                };
                // Browse uses its own process and scheduler. Give it only the
                // remaining budget without blocking or resetting the desktop.
                drop(desktop_lane);
                if let Some(runtime) = self.browse_runtime() {
                    let status = tokio::time::timeout_at(deadline, runtime.status_report())
                        .await
                        .unwrap_or_else(|_| {
                            crate::browser::browser_status_deadline_exceeded(
                                "Browse did not respond before the doctor deadline.",
                            )
                        });
                    for target in status.available_targets {
                        report.checks.push(sky_cua_platform::model::DoctorCheck {
                            name: "opencode_browse".into(),
                            ok: target.available,
                            detail: target.detail,
                        });
                    }
                }
                ServiceResponse::Doctor {
                    report: Box::new(report),
                }
            }
            ServiceRequest::SetupAccessibility => {
                match self
                    .with_desktop_deadline(self.backend.setup_accessibility())
                    .await
                {
                    Ok(report) => ServiceResponse::SetupAccessibility {
                        report: Box::new(report),
                    },
                    Err(error) => error_response(error.code, error.message),
                }
            }
            ServiceRequest::SetupWindowTargeting => {
                match self
                    .with_desktop_deadline(self.backend.setup_window_targeting())
                    .await
                {
                    Ok(report) => ServiceResponse::SetupWindowTargeting {
                        report: Box::new(report),
                    },
                    Err(error) => error_response(error.code, error.message),
                }
            }
            ServiceRequest::LaunchApplication { command, args } => {
                // Isolation gating lives at the client: the `desktop_launch_app`
                // MCP tool refuses unless the session is isolated. The daemon is
                // intentionally ignorant of xpra and launches into whatever
                // environment it was spawned with, so leak-safety rests on the
                // client gate plus the isolated daemon's sandbox spawn env —
                // consistent with the "client orchestrates, daemon ignorant"
                // design and the project's non-security-hardening posture.
                debug!(command = %command, "handling launch_application request");
                match self.backend.launch_application(&command, &args).await {
                    Ok(launched) => {
                        let destination_appshot = self
                            .capture_destination_appshot(Some(WindowTarget {
                                pid: Some(launched.pid),
                                ..Default::default()
                            }))
                            .await;
                        ServiceResponse::LaunchApplication {
                            pid: launched.pid,
                            diagnostics: if destination_appshot.is_none() {
                                vec![DiagnosticEntry {
                                    code: "DestinationAppShotUnavailable".into(),
                                    message: "application launched, but the exact destination window AppShot was unavailable".into(),
                                    details: None,
                                }]
                            } else {
                                vec![]
                            },
                            destination_appshot,
                            reused_running_instance: launched.reused_running_instance,
                            frontmost: None,
                        }
                    }
                    Err(error) => error_response(error.code, error.message),
                }
            }
            ServiceRequest::LaunchInstalledApplication { .. } => {
                unreachable!("an installed application launch takes the desktop lane itself")
            }
            ServiceRequest::ListApps => {
                debug!("handling list_apps request");
                let environment = match self
                    .with_desktop_deadline(self.backend.probe_environment())
                    .await
                {
                    Ok(environment) => environment,
                    Err(error) => return error_response(error.code, error.message),
                };
                match self.with_desktop_deadline(self.backend.list_apps()).await {
                    Ok(apps) => {
                        let diagnostics = self.backend.session_env_diagnostics();
                        ServiceResponse::ListApps {
                            environment,
                            apps,
                            diagnostics,
                        }
                    }
                    Err(error) => ServiceResponse::ListApps {
                        environment,
                        apps: Vec::new(),
                        diagnostics: {
                            let mut diagnostics = self.backend.session_env_diagnostics();
                            diagnostics.push(error.diagnostic());
                            diagnostics
                        },
                    },
                }
            }
            ServiceRequest::ListWindows => {
                debug!("handling list_windows request");
                let environment = match self
                    .with_desktop_deadline(self.backend.probe_environment())
                    .await
                {
                    Ok(environment) => environment,
                    Err(error) => return error_response(error.code, error.message),
                };
                match self
                    .with_desktop_deadline(self.backend.list_windows())
                    .await
                {
                    Ok(windows) => ServiceResponse::ListWindows {
                        environment,
                        windows,
                        diagnostics: Vec::new(),
                    },
                    Err(error) => ServiceResponse::ListWindows {
                        environment,
                        windows: Vec::new(),
                        diagnostics: vec![error.diagnostic()],
                    },
                }
            }
            ServiceRequest::FocusedWindow => {
                debug!("handling focused_window request");
                let environment = match self
                    .with_desktop_deadline(self.backend.probe_environment())
                    .await
                {
                    Ok(environment) => environment,
                    Err(error) => return error_response(error.code, error.message),
                };
                match self
                    .with_desktop_deadline(self.backend.focused_window())
                    .await
                {
                    Ok(window) => ServiceResponse::FocusedWindow {
                        environment,
                        window: window.map(Box::new),
                        diagnostics: Vec::new(),
                    },
                    Err(error) => ServiceResponse::FocusedWindow {
                        environment,
                        window: None,
                        diagnostics: vec![error.diagnostic()],
                    },
                }
            }
            ServiceRequest::ActivateWindow {
                mut target,
                context,
                background_only,
            } => {
                if background_only {
                    return error_response(
                        BackendErrorCode::BackgroundOnlyUnavailable.as_str(),
                        "Explicit window activation requires foreground access",
                    );
                }
                if let Some(context) = context.as_ref()
                    && let Err(message) = context.validate()
                {
                    return cua_error_response(
                        "SKY_CUA_INVALID_CONTEXT",
                        message,
                        Some(context),
                        Some("never"),
                    );
                }
                debug!(
                    target = ?target,
                    session_id = context.as_ref().map(|context| context.session_id.as_str()),
                    turn_id = context.as_ref().map(|context| context.turn_id.as_str()),
                    deadline_ms = context.as_ref().map(CuaRequestContext::deadline_ms),
                    "handling activate_window request"
                );
                // A title or application can name the shared window. Check the
                // window it resolves to, then activate exactly that one.
                if self.reserved_window().is_some() {
                    let resolved = self.backend.resolve_window_target(&target).await;
                    let checked = resolved.and_then(|window| {
                        self.check_reserved(Some(&window.window_id))?;
                        Ok(window)
                    });
                    match checked {
                        Ok(window) => {
                            target = WindowTarget {
                                window_id: Some(window.window_id),
                                pid: window.pid,
                                ..Default::default()
                            };
                        }
                        Err(error) => return error_response(error.code, error.message),
                    }
                }
                match self.backend.activate_window(target.clone()).await {
                    Ok(mut outcome) => {
                        let destination_appshot = if outcome.success {
                            self.capture_destination_appshot(Some(target)).await
                        } else {
                            None
                        };
                        if outcome.success && destination_appshot.is_none() {
                            outcome.diagnostics.push(DiagnosticEntry {
                                code: "DestinationAppShotUnavailable".to_string(),
                                message: "window activation succeeded, but an exact-window destination AppShot could not be captured".to_string(),
                                details: None,
                            });
                        }
                        ServiceResponse::ActivateWindow {
                            outcome,
                            destination_appshot,
                        }
                    }
                    Err(error) => {
                        let diagnostic = error.diagnostic();
                        ServiceResponse::ActivateWindow {
                            outcome: sky_cua_platform::model::ActionOutcome {
                                success: false,
                                message: error.message.clone(),
                                code: error.code.to_string(),
                                diagnostics: vec![diagnostic],
                                agent_cursor: None,
                            },
                            destination_appshot: None,
                        }
                    }
                }
            }
            ServiceRequest::GetAppState {
                selector,
                capture_screen,
            } => {
                debug!(selector = ?selector, ?capture_screen, "handling get_app_state request");
                let capture_guard = if capture_screen != CaptureScreenMode::Never {
                    Some(self.overlay.lock().await.prepare_for_capture())
                } else {
                    None
                };
                match self
                    .with_desktop_deadline(self.backend.get_app_state(selector, capture_screen))
                    .await
                {
                    Ok(mut snapshot) => {
                        let reused_capture = if capture_screen == CaptureScreenMode::IfChanged {
                            let snapshots = self.snapshots.lock().await;
                            reuse_unchanged_capture(&mut snapshot, snapshots.latest())
                        } else {
                            false
                        };
                        if reused_capture {
                            snapshot.diagnostics.push(DiagnosticEntry {
                                code: "CaptureScreenUnchanged".to_string(),
                                message: "Screen capture matched the previous model-facing image; reusing the previous screenshot path.".to_string(),
                                details: None,
                            });
                        }
                        if let Some(capture_guard) = capture_guard.as_ref() {
                            snapshot
                                .diagnostics
                                .extend(capture_guard.diagnostics.iter().cloned());
                        }
                        {
                            let mut overlay = self.overlay.lock().await;
                            overlay.apply_to_snapshot(&mut snapshot);
                            if let Some(capture_guard) = capture_guard {
                                snapshot
                                    .diagnostics
                                    .extend(overlay.restore_after_capture(capture_guard));
                            }
                        }
                        self.snapshots.lock().await.store(snapshot.clone());
                        ServiceResponse::GetAppState {
                            snapshot: Box::new(snapshot),
                        }
                    }
                    Err(error) => {
                        if let Some(capture_guard) = capture_guard {
                            let _ = self
                                .overlay
                                .lock()
                                .await
                                .restore_after_capture(capture_guard);
                        }
                        error_response(error.code, error.message)
                    }
                }
            }
            ServiceRequest::GetAppStateForWindow {
                target,
                capture_screen,
            } => {
                debug!(
                    target = ?target,
                    ?capture_screen,
                    "handling get_app_state_for_window request"
                );
                let deadline = tokio::time::Instant::now() + self.desktop_request_deadline;
                let windows = match self
                    .with_desktop_deadline_until(deadline, self.backend.list_windows())
                    .await
                {
                    Ok(windows) => windows,
                    Err(error) => return error_response(error.code, error.message),
                };
                let window = match super::linux_cua::resolve_exact_window(&windows, &target) {
                    Ok(window) => window,
                    Err(error) => return error_response(error.code, error.message),
                };
                let capture_guard = if capture_screen != CaptureScreenMode::Never {
                    Some(self.overlay.lock().await.prepare_for_capture())
                } else {
                    None
                };
                match self
                    .with_desktop_deadline_until(
                        deadline,
                        self.backend
                            .get_app_state_for_window(&window, capture_screen),
                    )
                    .await
                {
                    Ok(mut snapshot) => {
                        let reused_capture = if capture_screen == CaptureScreenMode::IfChanged {
                            let snapshots = self.snapshots.lock().await;
                            reuse_unchanged_capture(&mut snapshot, snapshots.latest())
                        } else {
                            false
                        };
                        if reused_capture {
                            snapshot.diagnostics.push(DiagnosticEntry {
                                code: "CaptureScreenUnchanged".to_string(),
                                message: "Screen capture matched the previous model-facing image; reusing the previous screenshot path.".to_string(),
                                details: None,
                            });
                        }
                        if let Some(capture_guard) = capture_guard.as_ref() {
                            snapshot
                                .diagnostics
                                .extend(capture_guard.diagnostics.iter().cloned());
                        }
                        {
                            let mut overlay = self.overlay.lock().await;
                            overlay.apply_to_snapshot(&mut snapshot);
                            if let Some(capture_guard) = capture_guard {
                                snapshot
                                    .diagnostics
                                    .extend(overlay.restore_after_capture(capture_guard));
                            }
                        }
                        self.snapshots.lock().await.store(snapshot.clone());
                        ServiceResponse::GetAppStateForWindow {
                            snapshot: Box::new(snapshot),
                        }
                    }
                    Err(error) => {
                        if let Some(capture_guard) = capture_guard {
                            let _ = self
                                .overlay
                                .lock()
                                .await
                                .restore_after_capture(capture_guard);
                        }
                        error_response(error.code, error.message)
                    }
                }
            }
            ServiceRequest::Screenshot {
                target,
                display_target,
            } => {
                if screenshot_selector_count(target.as_ref(), display_target.as_ref()) > 1 {
                    return error_response(
                        BackendErrorCode::InvalidRequest.as_str(),
                        "screenshot accepts exactly one capture selector: window target or display target",
                    );
                }
                debug!(
                    target = ?target,
                    display_target = ?display_target,
                    "handling screenshot request"
                );
                let capture_guard = Some(self.overlay.lock().await.prepare_for_capture());
                match self
                    .with_desktop_deadline(self.backend.screenshot(target, display_target))
                    .await
                {
                    Ok(mut snapshot) => {
                        if let Some(capture_guard) = capture_guard.as_ref() {
                            snapshot
                                .diagnostics
                                .extend(capture_guard.diagnostics.iter().cloned());
                        }
                        {
                            let mut overlay = self.overlay.lock().await;
                            overlay.apply_to_snapshot(&mut snapshot);
                            if let Some(capture_guard) = capture_guard {
                                snapshot
                                    .diagnostics
                                    .extend(overlay.restore_after_capture(capture_guard));
                            }
                        }
                        self.snapshots.lock().await.store(snapshot.clone());
                        ServiceResponse::Screenshot {
                            snapshot: Box::new(snapshot),
                        }
                    }
                    Err(error) => {
                        if let Some(capture_guard) = capture_guard {
                            let _ = self
                                .overlay
                                .lock()
                                .await
                                .restore_after_capture(capture_guard);
                        }
                        error_response(error.code, error.message)
                    }
                }
            }
            ServiceRequest::AppShotCapture {
                request_id,
                target,
                frontmost,
                flags,
            } => {
                let response = self
                    .handle_appshot_capture(request_id, target, frontmost, flags)
                    .await;
                if let ServiceResponse::AppShotCapture { result } = &response
                    && let Some(appshot) = result.appshot.as_ref()
                {
                    self.snapshots
                        .lock()
                        .await
                        .store_appshot((**appshot).clone());
                }
                response
            }
            ServiceRequest::AgentCursorStatus
            | ServiceRequest::SetAgentCursor { .. }
            | ServiceRequest::HideAgentCursor { .. }
            | ServiceRequest::ShowAgentCursor => {
                unreachable!("handled before taking the desktop lane")
            }
            ServiceRequest::ResetPortalTokens => {
                debug!("handling reset_portal_tokens request");
                match self.backend.reset_portal_tokens().await {
                    Ok(outcome) => ServiceResponse::ResetPortalTokens {
                        cleared: outcome.cleared,
                        token_path: outcome.token_path,
                        dropped_cached_session: outcome.dropped_cached_session,
                    },
                    Err(error) => error_response(error.code, error.message),
                }
            }
            ServiceRequest::McpAction { request, .. }
            | ServiceRequest::ExecuteAction { request } => {
                record(0, Mark::Writer);
                let mut request = *request;
                // The policy belongs on the closed wire envelope. Do not let a
                // misplaced flag in the open argument map silently downgrade.
                if request.arguments.get("background_only").is_some() {
                    return error_response(
                        "InvalidRequest",
                        "background_only must be on the MCP action envelope",
                    );
                }
                if request.snapshot_id.is_none() && action_requires_snapshot_context(&request) {
                    request.snapshot_id = self
                        .snapshots
                        .lock()
                        .await
                        .appshot(request.appshot_id.as_deref().unwrap_or_default())
                        .map(|appshot| appshot.action_snapshot.snapshot_id.clone());
                }
                if let Some(response) = self
                    .validate_action_appshot(&request, background_only)
                    .await
                {
                    return response;
                }
                let arrival_deadline = tokio::time::Instant::now() + ACTION_VISUAL_ARRIVAL_TIMEOUT;
                let visual_snapshot = request.snapshot_id.clone();
                let mut request = match self.enrich_action_request(request).await {
                    Ok(request) => request,
                    Err((code, message)) => return error_response(code, message),
                };
                // A drag can drop into any window on the screen.
                let leaves = request.action == ActionName::Drag
                    && !self.backend.drag_stays_in_window(&request);
                let window = request
                    .resolved_focused_app
                    .as_ref()
                    .and_then(|app| app.window_handle.as_deref())
                    .filter(|_| !leaves);
                if let Err(error) = self.check_reserved(window) {
                    return error_response(error.code, error.message);
                }
                record(0, Mark::Validation);
                if background_only {
                    if !self.backend.supports_mac_cua() || !request.arguments.is_object() {
                        return error_response(
                            BackendErrorCode::BackgroundOnlyUnavailable.as_str(),
                            "Background-only actions require macOS and an observed control",
                        );
                    }
                    // No cursor preparation or feedback, even for a refusal.
                    request.arguments["background_only"] = true.into();
                    let outcome = route_action(self.backend.as_ref(), request, peer).await;
                    return ServiceResponse::ExecuteAction { outcome };
                }
                // Raw desktop points stay raw for the overlay. Only the backend
                // needs the verified AppShot identity to recheck its window.
                let dispatch = request.clone();
                request.snapshot_id = visual_snapshot;
                if self.backend.supports_mac_cua() {
                    let visual = self.overlay.begin(&request);
                    let mut outcome =
                        route_action(self.backend.as_ref(), dispatch, peer.clone()).await;
                    visual.finish(&request, &mut outcome, peer.as_ref());
                    return ServiceResponse::ExecuteAction { outcome };
                }

                // Other desktop backends retain their arrival contract.
                let preparation = {
                    let mut overlay = self.overlay.lock().await;
                    overlay.prepare_action_visual(&request)
                };
                let mut pre_dispatch_diagnostics = preparation.diagnostics;
                if preparation.wait_for_arrival {
                    let remaining =
                        arrival_deadline.saturating_duration_since(tokio::time::Instant::now());
                    let host_timeout = remaining.saturating_sub(ACTION_VISUAL_REPLY_GRACE);
                    let arrival = if host_timeout.is_zero() {
                        None
                    } else {
                        Some(
                            tokio::time::timeout_at(arrival_deadline, async {
                                self.overlay
                                    .lock()
                                    .await
                                    .wait_for_action_visual_arrival(host_timeout)
                                    .await
                            })
                            .await,
                        )
                    };
                    match arrival {
                        Some(Ok(arrival)) => {
                            pre_dispatch_diagnostics.extend(arrival.diagnostics);
                            match arrival.outcome {
                                OverlayArrivalOutcome::Arrived => {}
                                OverlayArrivalOutcome::DeadlineElapsed => {
                                    pre_dispatch_diagnostics.push(DiagnosticEntry {
                                        code: "AgentCursorArrivalTimeout".to_string(),
                                        message: "Agent cursor did not reach the action target before the visual arrival timeout; input dispatch continued.".to_string(),
                                        details: Some(format!(
                                            "timeout_ms={} source=host_deadline",
                                            ACTION_VISUAL_ARRIVAL_TIMEOUT.as_millis()
                                        )),
                                    });
                                }
                                OverlayArrivalOutcome::Superseded => {
                                    pre_dispatch_diagnostics.push(DiagnosticEntry {
                                        code: "AgentCursorArrivalSuperseded".to_string(),
                                        message: "Agent cursor arrival wait was superseded; input dispatch continued.".to_string(),
                                        details: None,
                                    });
                                }
                                OverlayArrivalOutcome::Unavailable => {
                                    pre_dispatch_diagnostics.push(DiagnosticEntry {
                                        code: "AgentCursorArrivalUnavailable".to_string(),
                                        message: "Agent cursor arrival could not be confirmed; input dispatch continued.".to_string(),
                                        details: None,
                                    });
                                }
                            }
                        }
                        Some(Err(_)) | None => {
                            pre_dispatch_diagnostics.push(DiagnosticEntry {
                                code: "AgentCursorArrivalTimeout".to_string(),
                                message: "Agent cursor did not reach the action target before the visual arrival timeout; input dispatch continued.".to_string(),
                                details: Some(format!(
                                    "timeout_ms={} source=service_deadline",
                                    ACTION_VISUAL_ARRIVAL_TIMEOUT.as_millis()
                                )),
                            });
                        }
                    }
                }
                let mut outcome = route_action(self.backend.as_ref(), dispatch, peer).await;
                outcome.diagnostics.extend(pre_dispatch_diagnostics);
                let cursor_diagnostics = self
                    .overlay
                    .lock()
                    .await
                    .update_from_action(&request, &mut outcome);
                outcome.diagnostics.extend(cursor_diagnostics);
                ServiceResponse::ExecuteAction { outcome }
            }
        }
    }

    pub(super) async fn enrich_action_request(
        &self,
        mut request: ActionRequest,
    ) -> Result<ActionRequest, (&'static str, String)> {
        let Some(snapshot_id) = request.snapshot_id.as_deref() else {
            if action_requires_snapshot_context(&request) {
                return Err((
                    "ComputerUseInactive",
                    "Element-targeted actions require a current snapshot_id from get_app_state."
                        .to_string(),
                ));
            }
            if let Some(appshot_id) = request.appshot_id.as_deref() {
                // The fence accepted the window this AppShot's snapshot
                // names. If a newer snapshot replaced it since, or the AppShot
                // was evicted, the action fails rather than going to whatever
                // window has focus.
                let snapshot = {
                    let snapshots = self.snapshots.lock().await;
                    snapshots
                        .appshot(appshot_id)
                        .and_then(|appshot| {
                            snapshots.get_if_latest(&appshot.action_snapshot.snapshot_id)
                        })
                        .cloned()
                };
                let snapshot = snapshot.ok_or_else(|| {
                    (
                        "SnapshotStale",
                        format!(
                            "AppShot {appshot_id} or its snapshot is no longer the latest app state. Re-run get_app_state and retry."
                        ),
                    )
                })?;
                if self.backend.action_targeting() == ActionTargeting::RequestWindow {
                    request.snapshot_id = Some(snapshot.snapshot_id);
                }
                request.environment = Some(snapshot.environment);
                request.resolved_focused_app = snapshot.focused_app;
            } else {
                request.environment = Some(
                    self.backend
                        .probe_environment()
                        .await
                        .map_err(|error| (error.code, error.message))?,
                );
            }
            return Ok(request);
        };
        let snapshot = {
            let snapshots = self.snapshots.lock().await;
            if let Some(snapshot) = snapshots.get_if_latest(snapshot_id) {
                snapshot.clone()
            } else if snapshots.get(snapshot_id).is_some() {
                return Err((
                    "SnapshotStale",
                    format!(
                        "snapshot {snapshot_id} is no longer the latest app state. Re-run get_app_state and retry with the current snapshot_id."
                    ),
                ));
            } else {
                return Err((
                    "SnapshotStale",
                    format!("snapshot {snapshot_id} is not present in the service cache"),
                ));
            }
        };

        request.environment = Some(snapshot.environment.clone());
        request.resolved_capture = snapshot.capture.clone();
        request.resolved_focused_app = snapshot.focused_app.clone();

        request.resolved_element = resolve_action_element(
            &snapshot,
            &request.action,
            request.element_index,
            &request.arguments,
        )?;
        request.resolved_target_element = resolve_target_element(&snapshot, &request.arguments)?;

        Ok(request)
    }

    async fn validate_action_appshot(
        &self,
        request: &ActionRequest,
        background_only: bool,
    ) -> Option<ServiceResponse> {
        let appshot_id = request.appshot_id.as_deref();
        let mut observed = None;
        let (mut reason, target, focus_window_ids, snapshot_names_window) = {
            let snapshots = self.snapshots.lock().await;
            match appshot_id.and_then(|id| snapshots.appshot(id)) {
                None if appshot_id.is_none() => {
                    (AppShotRejectionReason::Missing, None, Vec::new(), false)
                }
                None => (AppShotRejectionReason::Stale, None, Vec::new(), false),
                Some(appshot) => {
                    let focus_window_ids = desktop_capture_focus_window_ids(&appshot.capture);
                    // The action is enriched from this snapshot, so the
                    // window it names is the one a backend that targets the
                    // request's own window will act on.
                    let snapshot_names_window = snapshots
                        .get(&appshot.action_snapshot.snapshot_id)
                        .and_then(|snapshot| snapshot.focused_app.as_ref())
                        .and_then(|app| app.window_handle.as_ref())
                        .is_some_and(|handle| focus_window_ids.contains(handle));
                    let target = match &appshot.capture {
                        AppShotCapture::Desktop { window_id, .. } => Some(WindowTarget {
                            window_id: Some(window_id.clone()),
                            ..Default::default()
                        }),
                        _ => None,
                    };
                    let appshot_snapshot_is_latest =
                        snapshots.is_latest(&appshot.action_snapshot.snapshot_id);
                    let snapshot_ok = match request.snapshot_id.as_deref() {
                        Some(id) => {
                            id == appshot.action_snapshot.snapshot_id && appshot_snapshot_is_latest
                        }
                        None => {
                            !action_requires_snapshot_context(request) && appshot_snapshot_is_latest
                        }
                    };
                    let reason = if snapshot_ok {
                        observed = Some(appshot.action_snapshot.snapshot_id.clone());
                        AppShotRejectionReason::WrongTarget
                    } else {
                        AppShotRejectionReason::Stale
                    };
                    (reason, target, focus_window_ids, snapshot_names_window)
                }
            }
        };

        if let Some(snapshot_id) = observed {
            match self.check_observation(&snapshot_id).await {
                Ok(()) => {}
                // A new AppShot under the same grants would not help.
                Err(error) if error.code == BackendErrorCode::PermissionRequired.as_str() => {
                    return Some(error_response(error.code, error.message));
                }
                Err(_) => reason = AppShotRejectionReason::Stale,
            }
        }

        // A valid appshot is accepted only when its snapshot is still latest;
        // its window is then verified the way the backend's targeting needs.
        if reason == AppShotRejectionReason::WrongTarget
            && match self.backend.action_targeting() {
                ActionTargeting::FocusedWindow => {
                    self.appshot_window_is_focused(&focus_window_ids).await
                }
                ActionTargeting::RequestWindow => {
                    snapshot_names_window && self.appshot_window_exists(target.as_ref()).await
                }
            }
        {
            return None;
        }

        if background_only {
            // Recovery capture would change overlay and observation state.
            return Some(error_response(
                "SnapshotStale",
                "Observe the exact window again before background input",
            ));
        }
        let capture_target = target;
        let frontmost = capture_target.is_none();
        let request_id = format!("recovery-{}", sky_cua_platform::snapshot::new_snapshot_id());
        let response = self
            .handle_appshot_capture(request_id, capture_target, frontmost, Default::default())
            .await;
        let fresh_appshot = match response {
            ServiceResponse::AppShotCapture { result } => {
                let mut appshot = result.appshot?;
                appshot.trigger = AppShotTrigger::Recovery;
                self.snapshots
                    .lock()
                    .await
                    .store_appshot((*appshot).clone());
                Some(appshot)
            }
            _ => None,
        };
        let Some(fresh_appshot) = fresh_appshot else {
            return Some(error_response(
                "AppShotRequired",
                "desktop action requires a fresh exact-window AppShot; capture was unavailable",
            ));
        };
        Some(ServiceResponse::AppShotRequired {
            rejection: Box::new(AppShotRequired {
                code: "AppShotRequired".to_string(),
                reason,
                message: "desktop state-changing actions require a present, fresh AppShot for the exact window and snapshot".to_string(),
                fresh_appshot,
            }),
        })
    }

    pub(super) async fn capture_destination_appshot(
        &self,
        target: Option<WindowTarget>,
    ) -> Option<Box<sky_cua_platform::model::AppShotEnvelope>> {
        let prepared = self.prepare_destination_appshot(target).await?;
        self.publish_destination_appshot(prepared).await
    }

    /// Captures a destination AppShot without publishing it, so a caller can
    /// verify it first; a dropped capture leaves no snapshot or artifact.
    pub(super) async fn prepare_destination_appshot(
        &self,
        target: Option<WindowTarget>,
    ) -> Option<super::appshot::PreparedAppShot<'_>> {
        let request_id = format!(
            "destination-{}",
            sky_cua_platform::snapshot::new_snapshot_id()
        );
        self.prepare_appshot_capture(request_id, target, false, Default::default())
            .await
            .ok()
    }

    pub(super) async fn publish_destination_appshot(
        &self,
        prepared: super::appshot::PreparedAppShot<'_>,
    ) -> Option<Box<sky_cua_platform::model::AppShotEnvelope>> {
        let mut appshot = self.publish_appshot(prepared).await.appshot?;
        appshot.trigger = AppShotTrigger::DesktopActivation;
        self.snapshots
            .lock()
            .await
            .store_appshot((*appshot).clone());
        Some(appshot)
    }
}

pub(super) fn action_requires_snapshot_context(request: &ActionRequest) -> bool {
    let has_snapshot_target = request.arguments.get("to_element_index").is_some();
    let has_semantic_selector = request.arguments.get("role").is_some()
        || request.arguments.get("name").is_some()
        || (request.arguments.get("text").is_some() && request.action != ActionName::TypeText)
        || request.arguments.get("states").is_some();

    if request
        .arguments
        .get("element_identifier")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
    {
        return has_snapshot_target;
    }

    matches!(
        request.action,
        ActionName::FocusElement
            | ActionName::ActivateElement
            | ActionName::SelectElement
            | ActionName::ExpandElement
            | ActionName::CollapseElement
            | ActionName::ToggleElement
            | ActionName::PerformAction
            | ActionName::SetValue
    ) || request.element_index.is_some()
        || has_snapshot_target
        || has_semantic_selector
}

fn screenshot_selector_count(
    target: Option<&WindowTarget>,
    display_target: Option<&DisplayTarget>,
) -> usize {
    usize::from(target.is_some()) + usize::from(display_target.is_some())
}
