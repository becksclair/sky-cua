//! Shared-session application launch by bundle identifier
//! (`LaunchInstalledApplication`).
//!
//! The daemon enforces the machine-level opt-in on every request, takes the
//! desktop lane with a bounded wait, launches or reuses exactly one instance
//! through the backend, then waits a bounded time for one stable window owned
//! by the returned pid. The destination AppShot of that exact window is
//! published only when the capture reports the same window and application
//! and the window still belongs to the pid afterwards; a rejected capture
//! leaves no action snapshot or artifact behind. Every other outcome keeps the
//! launch result and explains why no destination was attached; nothing is
//! ever relaunched and no other window is substituted.

use sky_cua_platform::model::{AppShotEnvelope, validate_bundle_identifier};

use super::appshot::PreparedAppShot;
use super::*;

/// How long a launch waits for another desktop request to finish. Nothing
/// has launched yet when this expires, so the refusal is safe to retry.
#[cfg(not(test))]
const LAUNCH_LANE_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const LAUNCH_LANE_WAIT: Duration = Duration::from_millis(100);

#[cfg(not(test))]
const LAUNCH_WINDOW_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const LAUNCH_WINDOW_WAIT: Duration = Duration::from_millis(200);
#[cfg(not(test))]
const LAUNCH_WINDOW_POLL: Duration = Duration::from_millis(250);
#[cfg(test)]
const LAUNCH_WINDOW_POLL: Duration = Duration::from_millis(10);
/// How long a listing started inside the window wait may run past it. Ending
/// the wait must not abandon an in-flight listing, which resets the backend
/// session and reads as a listing failure.
#[cfg(not(test))]
const LAUNCH_LISTING_GRACE: Duration = Duration::from_secs(5);
#[cfg(test)]
const LAUNCH_LISTING_GRACE: Duration = Duration::from_millis(500);
/// Shared bound on the closing observations: the post-capture ownership
/// check and the focus read.
#[cfg(not(test))]
const CLOSING_OBSERVATION_LIMIT: Duration = Duration::from_secs(5);
#[cfg(test)]
const CLOSING_OBSERVATION_LIMIT: Duration = Duration::from_millis(100);

/// Why no destination window could be chosen.
#[derive(Debug, PartialEq, Eq)]
enum LaunchWindowIssue {
    NoWindow,
    MultipleWindows(Vec<String>),
    Unsettled(Vec<String>),
    ListingFailed(String),
}

impl ServiceDaemon {
    pub(super) async fn handle_launch_installed_application(
        &self,
        bundle_id: String,
    ) -> ServiceResponse {
        if let Err(message) =
            sky_cua_platform::config::resolved_macos_app_launch_with_env(&self.env)
        {
            return error_response("MacosAppLaunchDisabled", message);
        }
        if let Err(message) = validate_bundle_identifier(&bundle_id) {
            return error_response(BackendErrorCode::InvalidRequest.as_str(), message);
        }
        let Ok(_desktop_lane) =
            tokio::time::timeout(LAUNCH_LANE_WAIT, self.desktop_lane.lock()).await
        else {
            return error_response(
                "DesktopBusy",
                format!(
                    "another desktop request held the desktop for {} s; nothing was launched, \
                     retry when it finishes",
                    LAUNCH_LANE_WAIT.as_secs_f32()
                ),
            );
        };
        // An opt-out that arrived while this request waited for the lane wins.
        if let Err(message) =
            sky_cua_platform::config::resolved_macos_app_launch_with_env(&self.env)
        {
            return error_response("MacosAppLaunchDisabled", message);
        }
        debug!(bundle_id, "handling launch_installed_application request");
        let launched = match self.backend.launch_installed_application(&bundle_id).await {
            Ok(launched) => launched,
            Err(error) => return error_response(error.code, error.message),
        };
        let pid = launched.pid;

        let mut diagnostics = Vec::new();
        let candidate = match self.await_unique_launch_window(pid).await {
            Ok(window)
                if window
                    .app_id
                    .as_deref()
                    .is_some_and(|app_id| !app_id.eq_ignore_ascii_case(&bundle_id)) =>
            {
                // Refuse before capturing another application's window.
                diagnostics.push(destination_unavailable(
                    "identity_mismatch",
                    "the launched pid's window reports another application, so it was not captured",
                    serde_json::json!({
                        "window_id": window.window_id,
                        "window_app_id": window.app_id,
                    }),
                ));
                None
            }
            Ok(window) => {
                let prepared = self
                    .prepare_destination_appshot(Some(WindowTarget {
                        window_id: Some(window.window_id.clone()),
                        pid: Some(pid),
                        ..Default::default()
                    }))
                    .await;
                match prepared {
                    Some(prepared) => Some((window, prepared)),
                    None => {
                        diagnostics.push(destination_unavailable(
                            "capture_failed",
                            "the launched window was found, but its exact-window capture failed; check doctor for Screen Recording and Accessibility",
                            serde_json::json!({ "window_id": window.window_id }),
                        ));
                        None
                    }
                }
            }
            Err(issue) => {
                diagnostics.push(launch_window_diagnostic(issue));
                None
            }
        };

        let closing = tokio::time::Instant::now() + CLOSING_OBSERVATION_LIMIT;
        let destination_appshot = match candidate {
            Some((window, prepared)) => {
                match self
                    .verify_launch_capture(&prepared, &window, &bundle_id, pid, closing)
                    .await
                {
                    Ok(()) => self.publish_destination_appshot(prepared).await,
                    Err(diagnostic) => {
                        // Dropping the capture removes its artifact and keeps
                        // the previous action snapshot current.
                        diagnostics.push(diagnostic);
                        None
                    }
                }
            }
            None => None,
        };
        let frontmost = self.observe_frontmost(pid, closing).await;
        ServiceResponse::LaunchApplication {
            pid,
            destination_appshot,
            diagnostics,
            reused_running_instance: launched.reused_running_instance,
            frontmost,
        }
    }

    /// Accepts a prepared capture only when it reports the launched window and
    /// application and, listed again afterwards, that window is still the
    /// pid's only visible window and still reports the application.
    async fn verify_launch_capture(
        &self,
        prepared: &PreparedAppShot<'_>,
        window: &WindowInfo,
        bundle_id: &str,
        pid: u32,
        deadline: tokio::time::Instant,
    ) -> Result<(), DiagnosticEntry> {
        let Some(appshot) = prepared.result.appshot.as_deref() else {
            return Err(destination_unavailable(
                "capture_failed",
                "the exact-window capture returned no AppShot",
                serde_json::json!({ "window_id": window.window_id }),
            ));
        };
        if !appshot_is_launch_window(appshot, window, bundle_id) {
            return Err(destination_unavailable(
                "identity_mismatch",
                "the destination capture did not report the launched window and application, so it was discarded",
                serde_json::json!({
                    "expected_window_id": window.window_id,
                    "captured": appshot_identity(appshot),
                }),
            ));
        }
        let windows = self
            .with_desktop_deadline_until(deadline, self.backend.list_windows())
            .await
            .map_err(|error| {
                destination_unavailable(
                    "capture_unverified",
                    "the launched window could not be listed again after the capture, so it was discarded",
                    serde_json::json!({ "window_id": window.window_id, "error": error.message }),
                )
            })?;
        let owned = windows
            .iter()
            .filter(|listed| listed.pid == Some(pid) && !listed.hidden)
            .collect::<Vec<_>>();
        match owned.as_slice() {
            [only]
                if only.window_id == window.window_id
                    && only
                        .app_id
                        .as_deref()
                        .is_none_or(|app_id| app_id.eq_ignore_ascii_case(bundle_id)) =>
            {
                Ok(())
            }
            [_, _, ..] => {
                let mut ids = owned
                    .iter()
                    .map(|listed| listed.window_id.clone())
                    .collect::<Vec<_>>();
                ids.sort();
                Err(destination_unavailable(
                    "multiple_windows",
                    "another window from the application appeared during the capture, so it was discarded; target one explicitly",
                    serde_json::json!({ "window_ids": ids }),
                ))
            }
            _ => Err(destination_unavailable(
                "identity_mismatch",
                "the launched window closed or changed owner or application during the capture, so it was discarded",
                serde_json::json!({ "window_id": window.window_id }),
            )),
        }
    }

    /// Waits for the set of visible windows owned by `pid` to be non-empty and
    /// identical on two consecutive listings, then requires exactly one.
    async fn await_unique_launch_window(&self, pid: u32) -> Result<WindowInfo, LaunchWindowIssue> {
        let deadline = tokio::time::Instant::now() + LAUNCH_WINDOW_WAIT;
        let listing_deadline = deadline + LAUNCH_LISTING_GRACE;
        let mut previous: Option<Vec<String>> = None;
        let mut last_error = None;
        loop {
            match self
                .with_desktop_deadline_until(listing_deadline, self.backend.list_windows())
                .await
            {
                Ok(windows) => {
                    let mut candidates = windows
                        .into_iter()
                        .filter(|window| window.pid == Some(pid) && !window.hidden)
                        .collect::<Vec<_>>();
                    candidates.sort_by(|a, b| a.window_id.cmp(&b.window_id));
                    let ids = candidates
                        .iter()
                        .map(|window| window.window_id.clone())
                        .collect::<Vec<_>>();
                    if !ids.is_empty() && previous.as_ref() == Some(&ids) {
                        return match candidates.len() {
                            1 => Ok(candidates.remove(0)),
                            _ => Err(LaunchWindowIssue::MultipleWindows(ids)),
                        };
                    }
                    previous = Some(ids);
                }
                Err(error) => {
                    // A failed listing breaks the run of identical samples.
                    previous = None;
                    last_error = Some(error.message);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(match (previous, last_error) {
                    (Some(ids), _) if ids.len() > 1 => LaunchWindowIssue::MultipleWindows(ids),
                    (Some(ids), _) if !ids.is_empty() => LaunchWindowIssue::Unsettled(ids),
                    (None, Some(message)) => LaunchWindowIssue::ListingFailed(message),
                    _ => LaunchWindowIssue::NoWindow,
                });
            }
            tokio::time::sleep(LAUNCH_WINDOW_POLL).await;
        }
    }

    /// Whether the focused window belongs to `pid`, or `None` when the
    /// focused window or its owner cannot be observed.
    async fn observe_frontmost(&self, pid: u32, deadline: tokio::time::Instant) -> Option<bool> {
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        // This optional read can be dropped on its own. The desktop deadline
        // helper also resets the AX session, invalidating the published AppShot.
        match tokio::time::timeout_at(deadline, self.backend.focused_window()).await {
            Ok(Ok(Some(window))) => window.pid.map(|owner| owner == pid),
            _ => None,
        }
    }
}

fn appshot_is_launch_window(
    appshot: &AppShotEnvelope,
    window: &WindowInfo,
    bundle_id: &str,
) -> bool {
    matches!(
        &appshot.capture,
        AppShotCapture::Desktop { window_id, app_id, .. }
            if window_id == &window.window_id && app_id.eq_ignore_ascii_case(bundle_id)
    )
}

fn appshot_identity(appshot: &AppShotEnvelope) -> serde_json::Value {
    match &appshot.capture {
        AppShotCapture::Desktop {
            window_id, app_id, ..
        } => serde_json::json!({ "window_id": window_id, "app_id": app_id }),
        _ => serde_json::json!({ "surface": "non_desktop" }),
    }
}

fn launch_window_diagnostic(issue: LaunchWindowIssue) -> DiagnosticEntry {
    let wait_ms = u64::try_from(LAUNCH_WINDOW_WAIT.as_millis()).unwrap_or(u64::MAX);
    match issue {
        LaunchWindowIssue::NoWindow => destination_unavailable(
            "no_window",
            "the application is running but showed no visible window within the wait; it was not relaunched",
            serde_json::json!({ "waited_ms": wait_ms }),
        ),
        LaunchWindowIssue::MultipleWindows(ids) => destination_unavailable(
            "multiple_windows",
            "the application has more than one visible window, so no destination was chosen; target one explicitly",
            serde_json::json!({ "window_ids": ids }),
        ),
        LaunchWindowIssue::Unsettled(ids) => destination_unavailable(
            "window_unsettled",
            "the application's windows were still changing when the wait ended; observe it again before acting",
            serde_json::json!({ "window_ids": ids, "waited_ms": wait_ms }),
        ),
        LaunchWindowIssue::ListingFailed(message) => destination_unavailable(
            "window_listing_failed",
            "windows could not be listed after the launch",
            serde_json::json!({ "error": message }),
        ),
    }
}

fn destination_unavailable(
    reason: &str,
    message: &str,
    mut details: serde_json::Value,
) -> DiagnosticEntry {
    if let Some(object) = details.as_object_mut() {
        object.insert("reason".into(), reason.into());
    }
    DiagnosticEntry {
        code: "DestinationAppShotUnavailable".into(),
        message: format!("application launched, but {message}"),
        details: Some(details.to_string()),
    }
}
