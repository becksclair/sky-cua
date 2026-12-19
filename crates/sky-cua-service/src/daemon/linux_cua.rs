//! Linux window-targeted exact state, verified effects (`linux.effect.v1`),
//! and verified reversible press sequences (`linux.sequence.v1`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{
    ActionName, ActionOutcome, ActionRequest, AppStateSnapshot, CaptureScreenMode, CuaCancellation,
    CuaRequestContext, ElementNode, LinuxSequence, MacEffect, MacEffectOutcome, MacEffectReceipt,
    MacSequenceEvidence, MacSequenceReceipt, MacSequenceStop as Stop, ServiceResponse, WindowInfo,
    WindowTarget,
};
use tokio::time::Instant;

use super::*;

pub(super) struct LinuxActionArgs {
    pub(super) context: Option<CuaRequestContext>,
    pub(super) window: WindowTarget,
    pub(super) snapshot_id: String,
    pub(super) request: ActionRequest,
    pub(super) effect: Option<MacEffect>,
    pub(super) post_action_sleep_ms: Option<u64>,
}

const LINUX_EFFECT_POLL_INTERVAL: Duration = Duration::from_millis(16);
const LINUX_EFFECT_MAX_READS: u32 = 96;
static LINUX_EFFECT_REVISION: AtomicU64 = AtomicU64::new(1);

const FORBIDDEN_ACTION_WINDOW_KEYS: &[&str] = &[
    "window_id",
    "pid",
    "app_id",
    "wm_class",
    "title",
    "window_title",
    "desktop_file_id",
    "tty",
    "terminal_pid",
    "terminal_command",
    "terminal_cwd",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum LinuxEffectState {
    Text(String),
    Selected(bool),
}

#[derive(Debug, Clone)]
enum LinuxEffectSelector {
    WindowTitle,
    ElementValue { backend_ref: String, role: String },
    ElementSelected { backend_ref: String, role: String },
}

#[derive(Debug, Clone)]
struct LinuxEffectBinding {
    selector: LinuxEffectSelector,
    before: LinuxEffectState,
    expected: LinuxEffectState,
}

enum EffectRead {
    State(LinuxEffectState),
    Torn,
}

/// Validate a `WindowTarget` for strict exact-window matching before
/// `normalize_empty_fields()` can strip `Some(0)` PIDs or blank fields.
/// Rejects `pid == Some(0)`, any unsupported terminal targeting fields
/// (`tty`, `terminal_pid`, `terminal_command`, `terminal_cwd`), and missing
/// `window_id`.
pub(super) fn validate_exact_window_target(
    target: &WindowTarget,
) -> Result<WindowTarget, BackendError> {
    if target.pid == Some(0) {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "exact window targeting rejects pid=0",
        ));
    }
    let has_terminal_field = target.terminal_pid.is_some()
        || target.tty.as_deref().is_some_and(|v| !v.trim().is_empty())
        || target
            .terminal_command
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty())
        || target
            .terminal_cwd
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty());
    if has_terminal_field {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "exact window targeting does not support terminal fields (tty, terminal_pid, terminal_command, terminal_cwd)",
        ));
    }
    let mut normalized = target.clone();
    normalized.normalize_empty_fields();
    if normalized.window_id.is_none() {
        return Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            "exact window targeting requires a non-empty window_id",
        ));
    }
    Ok(normalized)
}

/// Build an immutable window identity target from an already-resolved live
/// window, omitting `title` so subsequent `WindowTitle` effect polls and
/// sequence steps continue matching the exact same window across title changes.
fn immutable_window_identity(resolved: &WindowInfo) -> WindowTarget {
    WindowTarget {
        window_id: Some(resolved.window_id.clone()),
        pid: resolved.pid,
        app_id: resolved.app_id.clone(),
        wm_class: resolved.wm_class.clone(),
        title: None,
        ..Default::default()
    }
}

fn is_valid_positive_bounds(bounds: &RectF) -> bool {
    bounds.x.is_finite()
        && bounds.y.is_finite()
        && bounds.width.is_finite()
        && bounds.height.is_finite()
        && bounds.width > 0.0
        && bounds.height > 0.0
}

fn bounds_valid_and_unchanged(orig: Option<&RectF>, live: Option<&RectF>) -> bool {
    let (Some(orig), Some(live)) = (orig, live) else {
        return false;
    };
    is_valid_positive_bounds(orig)
        && is_valid_positive_bounds(live)
        && orig.space == live.space
        && (orig.x - live.x).abs() <= 2.0
        && (orig.y - live.y).abs() <= 2.0
        && (orig.width - live.width).abs() <= 2.0
        && (orig.height - live.height).abs() <= 2.0
}

/// Strictly resolve a `WindowTarget` against `windows` without ever substituting
/// another window. Requires a non-empty exact `window_id` plus exact matches for
/// any optional `pid`, `app_id`, `wm_class`, or `title` fields supplied.
pub(super) fn resolve_exact_window(
    windows: &[WindowInfo],
    target: &WindowTarget,
) -> Result<WindowInfo, BackendError> {
    let normalized = validate_exact_window_target(target)?;
    let window_id = normalized
        .window_id
        .as_deref()
        .expect("validated non-empty window_id");

    let matches: Vec<&WindowInfo> = windows
        .iter()
        .filter(|window| window.window_id == window_id)
        .filter(|window| normalized.pid.is_none_or(|pid| window.pid == Some(pid)))
        .filter(|window| {
            normalized.app_id.as_deref().is_none_or(|app_id| {
                window
                    .app_id
                    .as_deref()
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(app_id))
            })
        })
        .filter(|window| {
            normalized.wm_class.as_deref().is_none_or(|wm_class| {
                window
                    .wm_class
                    .as_deref()
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(wm_class))
            })
        })
        .filter(|window| {
            normalized
                .title
                .as_deref()
                .is_none_or(|title| window.title.as_deref() == Some(title))
        })
        .collect();

    match matches.as_slice() {
        [single] => Ok((*single).clone()),
        [] => Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            format!("no window matched exact window target window_id={window_id}"),
        )),
        _ => Err(BackendError::new(
            BackendErrorCode::InvalidRequest,
            format!(
                "window target window_id={window_id} was ambiguous ({} matching windows)",
                matches.len()
            ),
        )),
    }
}

fn snapshot_matches_target(snapshot: &AppStateSnapshot, target: &WindowTarget) -> bool {
    let Some(window_id) = target
        .window_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let Some(focused) = snapshot.focused_app.as_ref() else {
        return false;
    };
    if focused.window_handle.as_deref() != Some(window_id) {
        return false;
    }
    if let Some(pid) = target.pid
        && focused.pid != Some(pid)
    {
        return false;
    }
    if let Some(app_id) = target
        .app_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        let matches_app = focused.app_id.eq_ignore_ascii_case(app_id)
            || focused
                .desktop_file_id
                .as_deref()
                .is_some_and(|desktop_id| desktop_id.eq_ignore_ascii_case(app_id));
        if !matches_app {
            return false;
        }
    }
    true
}

fn is_protected_or_offscreen(node: &ElementNode) -> bool {
    if node.role.to_ascii_lowercase().contains("password") {
        return true;
    }
    if node
        .text
        .as_ref()
        .is_some_and(|text| text.content_suppressed)
    {
        return true;
    }
    node.state_flags.iter().any(|flag| {
        matches!(
            flag.trim().to_ascii_lowercase().as_str(),
            "offscreen" | "password" | "protection_unknown" | "protected"
        )
    })
}

fn bounded_text(value: Option<&str>) -> Result<String, BackendError> {
    value
        .filter(|text| (1..=256).contains(&text.len()))
        .map(str::to_owned)
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::SnapshotStale,
                "missing or oversized effect evidence",
            )
        })
}

impl LinuxEffectBinding {
    fn bind(
        snapshot: &AppStateSnapshot,
        effect: &MacEffect,
        prior_title: Option<&str>,
    ) -> Result<Self, BackendError> {
        effect
            .validate()
            .map_err(|reason| BackendError::new(BackendErrorCode::InvalidRequest, reason))?;

        match effect {
            MacEffect::WindowTitle { expected } => {
                let before_title = prior_title.or_else(|| {
                    snapshot
                        .focused_app
                        .as_ref()
                        .and_then(|app| app.window_title.as_deref())
                });
                let before = LinuxEffectState::Text(bounded_text(before_title)?);
                let expected = LinuxEffectState::Text(expected.clone());
                if before == expected {
                    return Err(BackendError::new(
                        BackendErrorCode::SnapshotStale,
                        "effect already present before dispatch",
                    ));
                }
                Ok(Self {
                    selector: LinuxEffectSelector::WindowTitle,
                    before,
                    expected,
                })
            }
            MacEffect::Value {
                element_index,
                expected,
            } => {
                let node = unique_bound_node(snapshot, *element_index)?;
                let raw = node.value.as_deref().or(node.name.as_deref());
                let before = LinuxEffectState::Text(bounded_text(raw)?);
                let expected = LinuxEffectState::Text(expected.clone());
                if before == expected {
                    return Err(BackendError::new(
                        BackendErrorCode::SnapshotStale,
                        "effect already present before dispatch",
                    ));
                }
                Ok(Self {
                    selector: LinuxEffectSelector::ElementValue {
                        backend_ref: node
                            .backend_ref
                            .clone()
                            .expect("checked in unique_bound_node"),
                        role: node.role.clone(),
                    },
                    before,
                    expected,
                })
            }
            MacEffect::Selected {
                element_index,
                expected,
            } => {
                let node = unique_bound_node(snapshot, *element_index)?;
                let before = LinuxEffectState::Selected(
                    node.state_flags
                        .iter()
                        .any(|f| f.trim().eq_ignore_ascii_case("selected")),
                );
                let expected = LinuxEffectState::Selected(*expected);
                if before == expected {
                    return Err(BackendError::new(
                        BackendErrorCode::SnapshotStale,
                        "effect already present before dispatch",
                    ));
                }
                Ok(Self {
                    selector: LinuxEffectSelector::ElementSelected {
                        backend_ref: node
                            .backend_ref
                            .clone()
                            .expect("checked in unique_bound_node"),
                        role: node.role.clone(),
                    },
                    before,
                    expected,
                })
            }
        }
    }

    fn read(
        &self,
        live_window: &WindowInfo,
        live_snapshot: &AppStateSnapshot,
        owner_pid: Option<u32>,
    ) -> Result<EffectRead, BackendError> {
        if !live_window.focused || live_window.hidden {
            return Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "target window lost focus or became hidden",
            ));
        }
        if owner_pid.is_some_and(|pid| live_window.pid != Some(pid)) {
            return Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "target window ownership changed",
            ));
        }
        let Some(focused) = live_snapshot.focused_app.as_ref() else {
            return Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "target window snapshot lost focused_app identity",
            ));
        };
        if focused.window_handle.as_deref() != Some(live_window.window_id.as_str())
            || owner_pid.is_some_and(|pid| focused.pid != Some(pid))
        {
            return Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "target window snapshot ownership mismatch",
            ));
        }

        match &self.selector {
            LinuxEffectSelector::WindowTitle => {
                let win_title = live_window.title.as_deref();
                let snap_title = focused.window_title.as_deref();
                if let (Some(wt), Some(st)) = (win_title, snap_title)
                    && wt != st
                {
                    return Ok(EffectRead::Torn);
                }
                let title = bounded_text(win_title.or(snap_title))?;
                Ok(EffectRead::State(LinuxEffectState::Text(title)))
            }
            LinuxEffectSelector::ElementValue { backend_ref, role } => {
                let node = find_live_element(&live_snapshot.elements, backend_ref, role)?;
                let raw = node.value.as_deref().or(node.name.as_deref());
                Ok(EffectRead::State(LinuxEffectState::Text(bounded_text(
                    raw,
                )?)))
            }
            LinuxEffectSelector::ElementSelected { backend_ref, role } => {
                let node = find_live_element(&live_snapshot.elements, backend_ref, role)?;
                let selected = node
                    .state_flags
                    .iter()
                    .any(|flag| flag.trim().eq_ignore_ascii_case("selected"));
                Ok(EffectRead::State(LinuxEffectState::Selected(selected)))
            }
        }
    }
}

fn unique_bound_node(
    snapshot: &AppStateSnapshot,
    element_index: usize,
) -> Result<&ElementNode, BackendError> {
    let node = snapshot
        .elements
        .get(element_index)
        .filter(|node| node.element_index == element_index)
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::SnapshotStale,
                format!("effect element_index {element_index} is not present in snapshot"),
            )
        })?;
    if is_protected_or_offscreen(node) {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "effect element is protected or offscreen",
        ));
    }
    let Some(backend_ref) = node
        .backend_ref
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "effect element has no backend_ref identity",
        ));
    };
    let count = snapshot
        .elements
        .iter()
        .filter(|candidate| candidate.backend_ref.as_deref() == Some(backend_ref))
        .count();
    if count != 1 {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "effect element backend_ref is not unique in snapshot",
        ));
    }
    Ok(node)
}

fn find_live_element<'a>(
    elements: &'a [ElementNode],
    backend_ref: &str,
    expected_role: &str,
) -> Result<&'a ElementNode, BackendError> {
    let matches: Vec<&ElementNode> = elements
        .iter()
        .filter(|node| node.backend_ref.as_deref() == Some(backend_ref))
        .collect();
    let [node] = matches.as_slice() else {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "effect element is missing or ambiguous in live snapshot",
        ));
    };
    if !node.role.eq_ignore_ascii_case(expected_role) || is_protected_or_offscreen(node) {
        return Err(BackendError::new(
            BackendErrorCode::SnapshotStale,
            "effect element changed role or became protected/offscreen",
        ));
    }
    Ok(*node)
}

fn is_pre_write_refusal_code(code: &str) -> bool {
    matches!(
        code,
        "InvalidRequest" | "SnapshotStale" | "NotImplemented" | "PermissionRequired"
    )
}

fn unknown_effect_outcome(diagnostics: Vec<DiagnosticEntry>) -> ActionOutcome {
    ActionOutcome {
        success: false,
        message: "Effect not established after possible input. Observe again without retrying."
            .to_string(),
        code: "SKY_CUA_ACTION_OUTCOME_UNKNOWN".to_string(),
        diagnostics,
        agent_cursor: None,
    }
}

fn linux_error(
    code: &'static str,
    message: impl Into<String>,
    context: Option<&CuaRequestContext>,
) -> ServiceResponse {
    if context.is_some() {
        cua_error_response(code, message, context, Some("never"))
    } else {
        error_response(code, message)
    }
}

impl ServiceDaemon {
    async fn run_until_deadline<T, Fut>(
        future: Fut,
        deadline: Instant,
        cancel: &CuaCancellation,
    ) -> Result<T, &'static str>
    where
        Fut: std::future::Future<Output = Result<T, BackendError>>,
    {
        if cancel.is_cancelled() {
            return Err("cancelled");
        }
        if Instant::now() >= deadline {
            return Err("deadline");
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err("cancelled"),
            () = tokio::time::sleep_until(deadline) => Err("deadline"),
            result = future => result.map_err(|_| "backend"),
        }
    }

    async fn poll_linux_effect(
        &self,
        target: &WindowTarget,
        owner_pid: Option<u32>,
        binding: &LinuxEffectBinding,
        deadline: Instant,
        cancel: &CuaCancellation,
    ) -> MacEffectReceipt {
        let mut receipt = MacEffectReceipt {
            outcome: MacEffectOutcome::Unknown,
            possible_write: true,
            revision: 0,
            reads: 0,
            fallback_reads: 0,
        };

        while !cancel.is_cancelled()
            && Instant::now() < deadline
            && receipt.reads < LINUX_EFFECT_MAX_READS
        {
            if receipt.reads != 0 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let sleep_for = remaining.min(LINUX_EFFECT_POLL_INTERVAL);
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(sleep_for) => {}
                }
                if cancel.is_cancelled() || Instant::now() >= deadline {
                    break;
                }
                receipt.fallback_reads += 1;
            }
            receipt.reads += 1;

            let Ok(windows) =
                Self::run_until_deadline(self.backend.list_windows(), deadline, cancel).await
            else {
                break;
            };
            let Ok(live_window) = resolve_exact_window(&windows, target) else {
                break;
            };
            if !live_window.focused
                || live_window.hidden
                || owner_pid.is_some_and(|pid| live_window.pid != Some(pid))
            {
                break;
            }
            let Ok(live_snapshot) = Self::run_until_deadline(
                self.backend
                    .get_app_state_for_window(&live_window, CaptureScreenMode::Never),
                deadline,
                cancel,
            )
            .await
            else {
                break;
            };
            let Ok(read) = binding.read(&live_window, &live_snapshot, owner_pid) else {
                break;
            };
            receipt.revision = LINUX_EFFECT_REVISION.fetch_add(1, Ordering::Relaxed);
            match read {
                EffectRead::Torn => continue,
                EffectRead::State(observed) => {
                    if observed == binding.before {
                        continue;
                    }
                    if observed != binding.expected {
                        break;
                    }
                    // Post-action focus/ownership re-validation on the exact window.
                    let Ok(confirm_windows) =
                        Self::run_until_deadline(self.backend.list_windows(), deadline, cancel)
                            .await
                    else {
                        break;
                    };
                    let Ok(confirm_window) = resolve_exact_window(&confirm_windows, target) else {
                        break;
                    };
                    let title_still_matches = match (&binding.selector, &binding.expected) {
                        (LinuxEffectSelector::WindowTitle, LinuxEffectState::Text(expected)) => {
                            confirm_window.title.as_deref() == Some(expected.as_str())
                        }
                        _ => true,
                    };
                    if confirm_window.focused
                        && !confirm_window.hidden
                        && owner_pid.is_none_or(|pid| confirm_window.pid == Some(pid))
                        && title_still_matches
                        && !cancel.is_cancelled()
                        && Instant::now() < deadline
                    {
                        receipt.outcome = MacEffectOutcome::Verified;
                    }
                    break;
                }
            }
        }

        receipt
    }

    pub(super) async fn handle_linux_action(
        &self,
        args: LinuxActionArgs,
        peer: CuaCancellation,
    ) -> ServiceResponse {
        let LinuxActionArgs {
            context,
            window,
            snapshot_id,
            mut request,
            effect,
            post_action_sleep_ms,
        } = args;
        if self.backend.supports_mac_cua() {
            return linux_error(
                "SKY_CUA_TARGET_UNAVAILABLE",
                "linux_action is unavailable on macOS services",
                context.as_ref(),
            );
        }
        if let Some(ctx) = context.as_ref()
            && let Err(message) = ctx.validate()
        {
            return cua_error_response(
                "SKY_CUA_INVALID_CONTEXT",
                message,
                Some(ctx),
                Some("never"),
            );
        }
        if post_action_sleep_ms.is_some_and(|ms| ms > 30_000) {
            return linux_error(
                "SKY_CUA_INVALID_ARGUMENT",
                "post_action_sleep_ms exceeds 30000",
                context.as_ref(),
            );
        }
        let window = match validate_exact_window_target(&window) {
            Ok(window) => window,
            Err(error) => {
                return linux_error("SKY_CUA_INVALID_ARGUMENT", error.message, context.as_ref());
            }
        };
        if snapshot_id.trim().is_empty() || snapshot_id.len() > 128 {
            return linux_error(
                "SKY_CUA_INVALID_ARGUMENT",
                "linux_action requires a valid snapshot_id",
                context.as_ref(),
            );
        }
        if request.arguments.get("background_only").is_some() {
            return linux_error(
                "SKY_CUA_INVALID_ARGUMENT",
                "background_only is not supported on linux_action",
                context.as_ref(),
            );
        }
        if let Some(forbidden_key) = FORBIDDEN_ACTION_WINDOW_KEYS
            .iter()
            .find(|key| request.arguments.get(**key).is_some())
        {
            return linux_error(
                "SKY_CUA_INVALID_ARGUMENT",
                format!(
                    "window-targeting override argument '{forbidden_key}' is not permitted on linux_action"
                ),
                context.as_ref(),
            );
        }
        if let Some(eff) = effect.as_ref() {
            if !matches!(
                request.action,
                ActionName::Click
                    | ActionName::ActivateElement
                    | ActionName::PerformAction
                    | ActionName::SetValue
            ) || request.element_index.is_none()
            {
                return linux_error(
                    "SKY_CUA_INVALID_ARGUMENT",
                    "expected effects require an indexed control action (click, activate_element, perform_action, or set_value) with element_index",
                    context.as_ref(),
                );
            }
            if request.arguments.get("element_identifier").is_some() {
                return linux_error(
                    "SKY_CUA_INVALID_ARGUMENT",
                    "element_identifier is not permitted when verifying an expected effect",
                    context.as_ref(),
                );
            }
            if let Err(reason) = eff.validate() {
                return linux_error("SKY_CUA_INVALID_ARGUMENT", reason, context.as_ref());
            }
        }

        let (_turn, desktop_lane, cancel, deadline) = if let Some(ctx) = context.as_ref() {
            match self.enter_turn(ctx, peer).await {
                Ok((turn, lane)) => {
                    let cancel = turn.cancellation.clone();
                    let deadline = turn.deadline;
                    (Some(turn), lane, cancel, deadline)
                }
                Err(error) => return *error,
            }
        } else {
            let deadline = Instant::now() + self.desktop_request_deadline;
            let lane = tokio::select! {
                biased;
                () = peer.cancelled() => {
                    return error_response(
                        "SKY_CUA_TURN_CANCELLED",
                        "linux_action cancelled while waiting for desktop lane",
                    );
                }
                () = tokio::time::sleep_until(deadline) => {
                    return error_response(
                        "SKY_CUA_DEADLINE_EXCEEDED",
                        "linux_action deadline elapsed while waiting for desktop lane",
                    );
                }
                lane = self.desktop_lane.lock() => lane,
            };
            (None, lane, peer, deadline)
        };

        if let Err(error) = self.check_reserved(window.window_id.as_deref()) {
            return linux_error(error.code, error.message, context.as_ref());
        }

        let snapshot = {
            let snapshots = self.snapshots.lock().await;
            let Some(snapshot) = snapshots.get_if_latest(&snapshot_id).cloned() else {
                return linux_error(
                    BackendErrorCode::SnapshotStale.as_str(),
                    format!("snapshot {snapshot_id} is not the latest app state"),
                    context.as_ref(),
                );
            };
            if snapshots.is_sequence_consumed(&snapshot_id) {
                return linux_error(
                    BackendErrorCode::SnapshotStale.as_str(),
                    format!("snapshot {snapshot_id} was already consumed by a sequence"),
                    context.as_ref(),
                );
            }
            if !snapshot_matches_target(&snapshot, &window) {
                return linux_error(
                    BackendErrorCode::SnapshotStale.as_str(),
                    "snapshot does not match the exact target window",
                    context.as_ref(),
                );
            }
            if let Some(ctx) = context.as_ref()
                && let Some(appshot_id) = ctx.appshot_id.as_deref()
            {
                let valid_appshot = snapshots.appshot(appshot_id).is_some_and(|shot| {
                    shot.action_snapshot.snapshot_id == snapshot_id
                        && shot
                            .action_snapshot
                            .session_id
                            .as_deref()
                            .is_none_or(|session| session == ctx.session_id)
                        && matches!(
                            &shot.capture,
                            AppShotCapture::Desktop { window_id, .. }
                                if window.window_id.as_deref() == Some(window_id.as_str())
                        )
                });
                if !valid_appshot {
                    return linux_error(
                        BackendErrorCode::SnapshotStale.as_str(),
                        "appshot_id does not match the current session, snapshot, and exact window",
                        context.as_ref(),
                    );
                }
            }
            snapshot
        };

        let owner_pid = window
            .pid
            .or_else(|| snapshot.focused_app.as_ref().and_then(|app| app.pid));

        let live_windows =
            match Self::run_until_deadline(self.backend.list_windows(), deadline, &cancel).await {
                Ok(windows) => windows,
                Err("cancelled") => {
                    return linux_error(
                        "SKY_CUA_TURN_CANCELLED",
                        "linux_action cancelled before dispatch",
                        context.as_ref(),
                    );
                }
                Err("deadline") => {
                    return linux_error(
                        "SKY_CUA_DEADLINE_EXCEEDED",
                        "linux_action deadline elapsed before dispatch",
                        context.as_ref(),
                    );
                }
                Err(_) => {
                    return linux_error(
                        BackendErrorCode::SnapshotStale.as_str(),
                        "failed to list windows before linux_action dispatch",
                        context.as_ref(),
                    );
                }
            };
        let live_window = match resolve_exact_window(&live_windows, &window) {
            Ok(w) => w,
            Err(error) => return linux_error(error.code, error.message, context.as_ref()),
        };
        if !live_window.focused
            || live_window.hidden
            || owner_pid.is_some_and(|pid| live_window.pid != Some(pid))
        {
            return linux_error(
                BackendErrorCode::SnapshotStale.as_str(),
                "target window is not focused, is hidden, or changed ownership before dispatch",
                context.as_ref(),
            );
        }
        let owner_pid = owner_pid.or(live_window.pid);
        let poll_target = immutable_window_identity(&live_window);

        let (binding, pre_snapshot) = if let Some(eff) = effect.as_ref() {
            let binding = match LinuxEffectBinding::bind(&snapshot, eff, None) {
                Ok(binding) => binding,
                Err(error) => return linux_error(error.code, error.message, context.as_ref()),
            };
            // Pre-write live baseline verification against the exact window.
            let pre_snapshot = match Self::run_until_deadline(
                self.backend
                    .get_app_state_for_window(&live_window, CaptureScreenMode::Never),
                deadline,
                &cancel,
            )
            .await
            {
                Ok(snap) => snap,
                Err("cancelled") => {
                    return linux_error(
                        "SKY_CUA_TURN_CANCELLED",
                        "linux_action cancelled during baseline check",
                        context.as_ref(),
                    );
                }
                Err("deadline") => {
                    return linux_error(
                        "SKY_CUA_DEADLINE_EXCEEDED",
                        "linux_action deadline elapsed during baseline check",
                        context.as_ref(),
                    );
                }
                Err(_) => {
                    return linux_error(
                        BackendErrorCode::SnapshotStale.as_str(),
                        "failed to verify baseline on exact target window",
                        context.as_ref(),
                    );
                }
            };
            match binding.read(&live_window, &pre_snapshot, owner_pid) {
                Ok(EffectRead::State(live_before)) if live_before == binding.before => {}
                _ => {
                    return linux_error(
                        BackendErrorCode::SnapshotStale.as_str(),
                        "effect baseline changed or could not be confirmed before dispatch",
                        context.as_ref(),
                    );
                }
            }
            (Some(binding), Some(pre_snapshot))
        } else {
            (None, None)
        };

        request.snapshot_id = Some(snapshot.snapshot_id.clone());
        request.environment = Some(snapshot.environment.clone());
        request.resolved_capture = snapshot.capture.clone();
        request.resolved_focused_app = snapshot.focused_app.clone();
        request.resolved_element = match resolve_action_element(
            &snapshot,
            &request.action,
            request.element_index,
            &request.arguments,
        ) {
            Ok(element) => element,
            Err((code, message)) => return linux_error(code, message, context.as_ref()),
        };
        request.resolved_target_element =
            match resolve_target_element(&snapshot, &request.arguments) {
                Ok(element) => element,
                Err((code, message)) => return linux_error(code, message, context.as_ref()),
            };

        if binding.is_some() {
            let Some(resolved) = request.resolved_element.as_ref() else {
                return linux_error(
                    "SKY_CUA_INVALID_ARGUMENT",
                    "expected effects require a resolved snapshot element",
                    context.as_ref(),
                );
            };
            let live_protected = pre_snapshot.as_ref().is_some_and(|pre| {
                resolved
                    .backend_ref
                    .as_deref()
                    .filter(|r| !r.trim().is_empty())
                    .is_some_and(|backend_ref| {
                        pre.elements.iter().any(|candidate| {
                            candidate.backend_ref.as_deref() == Some(backend_ref)
                                && is_protected_or_offscreen(candidate)
                        })
                    })
            });
            if is_protected_or_offscreen(resolved) || live_protected {
                return linux_error(
                    BackendErrorCode::SnapshotStale.as_str(),
                    "action target element is protected or offscreen",
                    context.as_ref(),
                );
            }
        }

        // A drag can drop into any window on the screen; enforce the same
        // reserved-window fence as desktop.rs when the drag may leave the window.
        let leaves =
            request.action == ActionName::Drag && !self.backend.drag_stays_in_window(&request);
        let reserved_window = window.window_id.as_deref().filter(|_| !leaves);
        if let Err(error) = self.check_reserved(reserved_window) {
            return linux_error(error.code, error.message, context.as_ref());
        }

        if cancel.is_cancelled() {
            return linux_error(
                "SKY_CUA_TURN_CANCELLED",
                "linux_action cancelled before dispatch",
                context.as_ref(),
            );
        }
        if Instant::now() >= deadline {
            return linux_error(
                "SKY_CUA_DEADLINE_EXCEEDED",
                "linux_action deadline elapsed before dispatch",
                context.as_ref(),
            );
        }

        // Dispatch the write; drain even if deadline or cancellation fires mid-write.
        let dispatch_fut = route_action(self.backend.as_ref(), request, None);
        tokio::pin!(dispatch_fut);
        let sleep_deadline = tokio::time::sleep_until(deadline);
        tokio::pin!(sleep_deadline);
        let (mut outcome, deadline_elapsed) = tokio::select! {
            outcome = &mut dispatch_fut => (outcome, false),
            () = &mut sleep_deadline => {
                cancel.cancel();
                (dispatch_fut.await, true)
            }
        };

        let response = if let Some(binding) = binding {
            if !outcome.success {
                if !deadline_elapsed
                    && !cancel.is_cancelled()
                    && is_pre_write_refusal_code(&outcome.code)
                {
                    drop(desktop_lane);
                    return linux_error(
                        if outcome.code == "SnapshotStale" {
                            "SnapshotStale"
                        } else {
                            "SKY_CUA_INVALID_ARGUMENT"
                        },
                        outcome.message,
                        context.as_ref(),
                    );
                }
                let unknown_receipt = MacEffectReceipt {
                    outcome: MacEffectOutcome::Unknown,
                    possible_write: true,
                    revision: 0,
                    reads: 0,
                    fallback_reads: 0,
                };
                ServiceResponse::LinuxAction {
                    snapshot_id,
                    effect: Some(unknown_receipt),
                    outcome: unknown_effect_outcome(outcome.diagnostics),
                }
            } else {
                let receipt = if deadline_elapsed || cancel.is_cancelled() {
                    MacEffectReceipt {
                        outcome: MacEffectOutcome::Unknown,
                        possible_write: true,
                        revision: 0,
                        reads: 0,
                        fallback_reads: 0,
                    }
                } else {
                    self.poll_linux_effect(&poll_target, owner_pid, &binding, deadline, &cancel)
                        .await
                };
                let final_outcome = if receipt.outcome == MacEffectOutcome::Verified {
                    outcome.success = true;
                    outcome.code = "Completed".to_string();
                    outcome
                } else {
                    unknown_effect_outcome(outcome.diagnostics)
                };
                ServiceResponse::LinuxAction {
                    snapshot_id,
                    effect: Some(receipt),
                    outcome: final_outcome,
                }
            }
        } else if deadline_elapsed || cancel.is_cancelled() {
            linux_error(
                "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
                "the action may have completed before cancellation or deadline was observed",
                context.as_ref(),
            )
        } else {
            ServiceResponse::LinuxAction {
                snapshot_id,
                effect: None,
                outcome,
            }
        };

        drop(desktop_lane);

        if let Some(sleep_ms) = post_action_sleep_ms
            && sleep_ms > 0
            && matches!(
                &response,
                ServiceResponse::LinuxAction { outcome, .. } if outcome.success
            )
        {
            let sleep_dur = Duration::from_millis(sleep_ms);
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                () = tokio::time::sleep_until(deadline) => {}
                () = tokio::time::sleep(sleep_dur) => {}
            }
        }

        response
    }

    pub(super) async fn handle_linux_sequence(
        &self,
        context: Option<CuaRequestContext>,
        plan: &LinuxSequence,
        peer: CuaCancellation,
    ) -> ServiceResponse {
        if self.backend.supports_mac_cua() {
            return linux_error(
                "SKY_CUA_TARGET_UNAVAILABLE",
                "linux_sequence is unavailable on macOS services",
                context.as_ref(),
            );
        }
        if let Some(ctx) = context.as_ref() {
            if let Err(message) = ctx.validate() {
                return cua_error_response(
                    "SKY_CUA_INVALID_CONTEXT",
                    message,
                    Some(ctx),
                    Some("never"),
                );
            }
            if ctx.session_id.len() > 128 || ctx.turn_id.len() > 128 {
                return cua_error_response(
                    "SKY_CUA_INVALID_ARGUMENT",
                    "identifier too long",
                    Some(ctx),
                    Some("never"),
                );
            }
        }
        if let Err(message) = plan.validate() {
            return linux_error("SKY_CUA_INVALID_ARGUMENT", message, context.as_ref());
        }
        let initial_window_target = match validate_exact_window_target(&plan.window) {
            Ok(target) => target,
            Err(error) => {
                return linux_error("SKY_CUA_INVALID_ARGUMENT", error.message, context.as_ref());
            }
        };

        let mut receipt = MacSequenceReceipt {
            stop: Stop::Refused,
            verified: Vec::new(),
            last_possible_write: None,
            skipped: plan.steps.iter().map(|step| step.id).collect(),
            revision: None,
        };
        let response = |receipt| ServiceResponse::LinuxSequence {
            snapshot_id: plan.snapshot_id.clone(),
            receipt,
        };

        let now = Instant::now();
        let remaining = Duration::from_millis(plan.deadline_unix_ms).saturating_sub(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        if remaining.is_zero() {
            receipt.stop = Stop::Deadline;
            return response(receipt);
        }
        if remaining > Duration::from_secs(5) {
            return linux_error(
                "SKY_CUA_INVALID_ARGUMENT",
                "sequence deadline must be within five seconds",
                context.as_ref(),
            );
        }
        if plan.background_only {
            return response(receipt);
        }
        let deadline = match context.as_ref() {
            Some(ctx) => now + remaining.min(Duration::from_millis(u64::from(ctx.deadline_ms()))),
            None => now + remaining,
        };

        let (_turn, _lane, cancel) = if let Some(ctx) = context.as_ref() {
            match self.enter_turn_until(ctx, peer.clone(), deadline).await {
                Ok((turn, lane)) => {
                    let cancel = turn.cancellation.clone();
                    (Some(turn), lane, cancel)
                }
                Err(error) => {
                    if Instant::now() >= deadline {
                        receipt.stop = Stop::Deadline;
                        return response(receipt);
                    }
                    if peer.is_cancelled() {
                        receipt.stop = Stop::Cancelled;
                        return response(receipt);
                    }
                    return *error;
                }
            }
        } else {
            let lane = tokio::select! {
                biased;
                () = peer.cancelled() => {
                    receipt.stop = Stop::Cancelled;
                    return response(receipt);
                }
                () = tokio::time::sleep_until(deadline) => {
                    receipt.stop = Stop::Deadline;
                    return response(receipt);
                }
                lane = self.desktop_lane.lock() => lane,
            };
            (None, lane, peer)
        };

        if let Err(error) = self.check_reserved(initial_window_target.window_id.as_deref()) {
            return linux_error(error.code, error.message, context.as_ref());
        }

        let appshot_valid = |snapshots: &SnapshotManager| -> bool {
            let Some(ctx) = context.as_ref() else {
                return true;
            };
            let Some(appshot_id) = ctx.appshot_id.as_deref() else {
                return true;
            };
            snapshots.appshot(appshot_id).is_some_and(|shot| {
                shot.action_snapshot.snapshot_id == plan.snapshot_id
                    && shot.coverage.semantics_complete
                    && !shot.coverage.projection_truncated
                    && shot
                        .action_snapshot
                        .session_id
                        .as_deref()
                        .is_none_or(|session| session == ctx.session_id)
                    && matches!(
                        &shot.capture,
                        AppShotCapture::Desktop { window_id, .. }
                            if initial_window_target.window_id.as_deref()
                                == Some(window_id.as_str())
                    )
            })
        };

        // Validate latest snapshot, single-use status, AppShot coverage/ownership,
        // and plan grounding BEFORE consuming anything.
        let snapshot = {
            let snapshots = self.snapshots.lock().await;
            let Some(source) = snapshots.get_if_latest(&plan.snapshot_id).cloned() else {
                tracing::info!(gate = "latest", "linux sequence stopped");
                return response(receipt);
            };
            if snapshots.is_sequence_consumed(&plan.snapshot_id) {
                tracing::info!(gate = "consumed", "linux sequence stopped");
                return response(receipt);
            }
            if !appshot_valid(&snapshots) {
                tracing::info!(gate = "appshot", "linux sequence stopped");
                return response(receipt);
            }
            if !plan.grounded(&source) {
                tracing::info!(gate = "grounding", "linux sequence stopped");
                return response(receipt);
            }
            source
        };

        let mut owner_pid = initial_window_target
            .pid
            .or_else(|| snapshot.focused_app.as_ref().and_then(|app| app.pid));
        let mut pinned_target: Option<WindowTarget> = None;
        let mut prior_title = snapshot
            .focused_app
            .as_ref()
            .and_then(|app| app.window_title.clone());

        for (step_idx, step) in plan.steps.iter().enumerate() {
            {
                let snapshots = self.snapshots.lock().await;
                if !snapshots.is_latest(&plan.snapshot_id)
                    || (step_idx == 0 && snapshots.is_sequence_consumed(&plan.snapshot_id))
                {
                    tracing::info!(gate = "current", "linux sequence stopped");
                    break;
                }
            }
            if Instant::now() >= deadline {
                receipt.stop = Stop::Deadline;
                break;
            }
            if cancel.is_cancelled() {
                receipt.stop = Stop::Cancelled;
                break;
            }

            let Ok(binding) =
                LinuxEffectBinding::bind(&snapshot, &step.effect, prior_title.as_deref())
            else {
                tracing::info!(gate = "bind", "linux sequence stopped");
                break;
            };

            // Live exact-window & target button preflight before write.
            let Ok(windows) =
                Self::run_until_deadline(self.backend.list_windows(), deadline, &cancel).await
            else {
                receipt.stop = if Instant::now() >= deadline {
                    Stop::Deadline
                } else if cancel.is_cancelled() {
                    Stop::Cancelled
                } else {
                    Stop::Refused
                };
                break;
            };
            let lookup_target = pinned_target.as_ref().unwrap_or(&initial_window_target);
            let Ok(live_window) = resolve_exact_window(&windows, lookup_target) else {
                tracing::info!(gate = "window", "linux sequence stopped");
                break;
            };
            if !live_window.focused
                || live_window.hidden
                || owner_pid.is_some_and(|pid| live_window.pid != Some(pid))
            {
                tracing::info!(gate = "focus", "linux sequence stopped");
                break;
            }
            if pinned_target.is_none() {
                owner_pid = owner_pid.or(live_window.pid);
                pinned_target = Some(immutable_window_identity(&live_window));
            }
            let Ok(live_snapshot) = Self::run_until_deadline(
                self.backend
                    .get_app_state_for_window(&live_window, CaptureScreenMode::Never),
                deadline,
                &cancel,
            )
            .await
            else {
                receipt.stop = if Instant::now() >= deadline {
                    Stop::Deadline
                } else if cancel.is_cancelled() {
                    Stop::Cancelled
                } else {
                    Stop::Refused
                };
                break;
            };
            match binding.read(&live_window, &live_snapshot, owner_pid) {
                Ok(EffectRead::State(observed)) if observed == binding.before => {}
                _ => {
                    tracing::info!(gate = "baseline", "linux sequence stopped");
                    break;
                }
            }
            let orig_node = &snapshot.elements[step.element_index];
            let Some(orig_ref) = orig_node.backend_ref.as_deref() else {
                break;
            };
            let Ok(live_button) =
                find_live_element(&live_snapshot.elements, orig_ref, &orig_node.role)
            else {
                tracing::info!(gate = "control", "linux sequence stopped");
                break;
            };
            if live_button.name != orig_node.name
                || !live_button
                    .state_flags
                    .iter()
                    .any(|f| f.trim().eq_ignore_ascii_case("enabled"))
                || !bounds_valid_and_unchanged(
                    orig_node.bounds.as_ref(),
                    live_button.bounds.as_ref(),
                )
            {
                tracing::info!(gate = "control_state", "linux sequence stopped");
                break;
            }

            if step_idx == 0 {
                // Unconditionally mark/consume the sequence observation right
                // before dispatching step 0 so it can never be replayed even
                // when context or appshot_id is omitted.
                let mut snapshots = self.snapshots.lock().await;
                if !snapshots.is_latest(&plan.snapshot_id) || !appshot_valid(&snapshots) {
                    tracing::info!(gate = "consume", "linux sequence stopped");
                    break;
                }
                if let Some(appshot_id) = context.as_ref().and_then(|ctx| ctx.appshot_id.as_deref())
                    && snapshots.consume_appshot(appshot_id).is_none()
                {
                    tracing::info!(gate = "consume_appshot", "linux sequence stopped");
                    break;
                }
                if !snapshots.consume_sequence_snapshot(&plan.snapshot_id) {
                    tracing::info!(gate = "consume_snapshot", "linux sequence stopped");
                    break;
                }
            }

            let started = Instant::now();
            let action_request = ActionRequest {
                action: ActionName::Click,
                appshot_id: None,
                snapshot_id: Some(snapshot.snapshot_id.clone()),
                element_index: Some(step.element_index),
                arguments: serde_json::json!({}),
                resolved_element: Some(live_button.clone()),
                resolved_target_element: None,
                resolved_capture: snapshot.capture.clone(),
                resolved_focused_app: snapshot.focused_app.clone(),
                environment: Some(snapshot.environment.clone()),
            };

            let dispatch_fut = route_action(self.backend.as_ref(), action_request, None);
            tokio::pin!(dispatch_fut);
            let sleep_deadline = tokio::time::sleep_until(deadline);
            tokio::pin!(sleep_deadline);
            let (dispatch_outcome, deadline_elapsed) = tokio::select! {
                outcome = &mut dispatch_fut => (outcome, false),
                () = &mut sleep_deadline => {
                    cancel.cancel();
                    (dispatch_fut.await, true)
                }
            };

            if !dispatch_outcome.success
                && !deadline_elapsed
                && !cancel.is_cancelled()
                && is_pre_write_refusal_code(&dispatch_outcome.code)
            {
                tracing::info!(gate = "no_write", "linux sequence stopped");
                receipt.stop = Stop::Refused;
                break;
            }

            receipt.last_possible_write = Some(step.id);
            receipt.skipped.remove(0);

            if !dispatch_outcome.success || deadline_elapsed || cancel.is_cancelled() {
                receipt.stop = Stop::Unknown;
                break;
            }

            let poll_target = pinned_target
                .as_ref()
                .expect("pinned on step 0 before dispatch");
            let effect = self
                .poll_linux_effect(poll_target, owner_pid, &binding, deadline, &cancel)
                .await;
            let verify_outcome = ActionOutcome {
                success: true,
                message: String::new(),
                code: "Completed".to_string(),
                diagnostics: Vec::new(),
                agent_cursor: None,
            };
            if !effect.consistent_with(&verify_outcome)
                || effect.revision <= receipt.revision.unwrap_or(0)
                || cancel.is_cancelled()
                || Instant::now() >= deadline
            {
                receipt.stop = Stop::Unknown;
                break;
            }

            receipt.revision = Some(effect.revision);
            receipt.verified.push(MacSequenceEvidence {
                id: step.id,
                elapsed_us: started.elapsed().as_micros() as u64,
                effect,
            });
            prior_title = step.title().map(str::to_owned);
        }

        if receipt.verified.len() == plan.steps.len() {
            receipt.stop = Stop::Complete;
        }
        response(receipt)
    }
}
