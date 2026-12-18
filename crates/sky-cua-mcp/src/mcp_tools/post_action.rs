//! Client-side post-action desktop observation for macOS MCP tools.
//!
//! After a state-changing macOS desktop MCP action returns (completed or with
//! an uncertain outcome), this module requests a fresh exact-window AppShot
//! through the existing service wire contract, compares it with the cached
//! baseline observation for that window, and appends bounded text (plus an
//! image only when controls cannot explain the result) to the action reply.
//!
//! Security and authority invariants:
//! - The action outcome is always authoritative: a failed post-action capture
//!   never turns a completed action into an error, never retries the action,
//!   and never clears `isError` on an uncertain outcome.
//! - Password and suppressed text are stripped on ingest so hidden values are
//!   never stored, compared, or emitted.
//! - Changed controls report `changed` or `unchanged`, never `verified` (which
//!   belongs exclusively to a checked press receipt).
//! - Cancellation and disconnect skip starting a new capture.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Mutex;

use serde_json::{Value, json};
use sky_cua_platform::model::{
    AppShotAccessibilityStatus, AppShotCapture, AppShotCaptureFlags, AppShotCaptureResult,
    AppShotConsistency, AppShotEnvelope, CuaRequestContext, DiagnosticEntry, MacWindowTarget,
    ObservationCause, ServiceRequest, ServiceResponse, WindowTarget,
};

use super::McpService;
use crate::mcp_server::ModelSessionInfo;

const MAX_CACHED_OBSERVATIONS: usize = 16;
const MAX_DIFF_CHANGES: usize = 12;
const LARGE_CHANGE_MIN_COUNT: usize = 4;
const MAX_COMPACT_LIST_CONTROLS: usize = 40;
const MAX_LABEL_BYTES: usize = 128;
const MAX_VALUE_BYTES: usize = 256;
const MAX_STATE_FLAGS: usize = 8;
const MAX_OBSERVATION_TEXT_BYTES: usize = 12 * 1024;
/// The action is already done. A stuck app must not hold its reply long enough
/// for a host to give up on the call and lose the outcome.
const FOLLOW_UP_BUDGET_MS: u64 = 5_000;
/// Maximum elapsed wait before giving up on a delayed UI change after an
/// unchecked action.
const CHANGE_WAIT_LIMIT_MS: u64 = 1_000;
/// Growing pauses before each extra capture when waiting for a delayed change
/// (at most three extra captures).
const CHANGE_WAIT_PAUSES_MS: [u64; 3] = [100, 200, 400];

/// The service reports each raise once, to the next action or capture. A look
/// that receives one must pass it on, because no later request will repeat it.
pub(super) const WINDOW_RAISED: &str = "WindowOrderChanged";

#[derive(Debug, Default)]
pub struct DesktopObservationCache {
    entries: Mutex<VecDeque<RecordedDesktopObservation>>,
}

impl DesktopObservationCache {
    pub(crate) fn record_capture_result(&self, result: &AppShotCaptureResult) {
        let Some(appshot) = result.appshot.as_deref() else {
            return;
        };
        let Some(entry) = RecordedDesktopObservation::from_appshot(appshot, result.application.pid)
        else {
            return;
        };
        self.insert(entry);
    }

    pub(crate) fn record_appshot(&self, appshot: &AppShotEnvelope, pid_hint: Option<u32>) {
        let Some(entry) = RecordedDesktopObservation::from_appshot(appshot, pid_hint) else {
            return;
        };
        self.insert(entry);
    }

    pub(super) fn lookup(
        &self,
        appshot_id: &str,
        snapshot_id: Option<&str>,
    ) -> Option<RecordedDesktopObservation> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries
            .iter()
            .rev()
            .find(|entry| entry.appshot_id == appshot_id)
            .or_else(|| {
                snapshot_id.and_then(|snapshot_id| {
                    entries
                        .iter()
                        .rev()
                        .find(|entry| entry.snapshot_id == snapshot_id)
                })
            })
            .cloned()
    }

    fn insert(&self, entry: RecordedDesktopObservation) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|existing| existing.appshot_id != entry.appshot_id);
        if entries.len() >= MAX_CACHED_OBSERVATIONS {
            entries.pop_front();
        }
        entries.push_back(entry);
    }
}

#[derive(Debug, Clone)]
pub(super) struct RecordedDesktopObservation {
    pub(super) appshot_id: String,
    pub(super) snapshot_id: String,
    pub(super) session_id: Option<String>,
    pub(super) pid: Option<u32>,
    pub(super) window_id: String,
    app_id: String,
    title: Option<String>,
    raw_title: Option<String>,
    image_sha256: Option<String>,
    controls: Vec<ControlEntry>,
    total_semantic_nodes: Option<u64>,
    semantics_complete: bool,
    projection_truncated: bool,
    has_partial_ax_diagnostic: bool,
}

pub(super) struct SequenceEligibilityRequest<'a> {
    pub(super) session_id: &'a str,
    pub(super) pid: u32,
    pub(super) window_id: &'a str,
    pub(super) appshot_id: &'a str,
    pub(super) snapshot_id: &'a str,
    pub(super) step_indices: &'a [usize],
    pub(super) first_expected_title: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ControlLocator {
    role: String,
    name: String,
    /// Ancestor `(role, name)` from immediate parent up to root.
    /// Root window omits its title because a press may change the window title.
    ancestors: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlMatchFailure {
    /// A partial or truncated tree cannot show that a match is the only one.
    TreeIncomplete,
    Missing,
    Unnamed,
    Ambiguous,
    Disabled,
    Hidden,
    HiddenText,
}

impl ControlMatchFailure {
    pub(super) fn stop_reason(self) -> &'static str {
        match self {
            Self::TreeIncomplete => "tree_incomplete",
            Self::Missing => "control_not_found",
            Self::Unnamed => "control_unnamed",
            Self::Ambiguous => "control_ambiguous",
            Self::Disabled => "control_disabled",
            Self::Hidden => "control_hidden",
            Self::HiddenText => "control_hidden_text",
        }
    }

    pub(super) fn describe(self, subject: &str) -> String {
        match self {
            Self::TreeIncomplete => {
                format!("{subject} cannot be matched safely because the control list is incomplete")
            }
            Self::Missing => format!("{subject} was not found in the observation"),
            Self::Unnamed => format!("{subject} has no name and cannot be matched after step 1"),
            Self::Ambiguous => format!("{subject} matched multiple controls; refusing to guess"),
            Self::Disabled => format!("{subject} is disabled"),
            Self::Hidden => format!("{subject} is hidden or offscreen"),
            Self::HiddenText => format!("{subject} contains hidden or password-protected text"),
        }
    }
}

impl RecordedDesktopObservation {
    fn tree_complete(&self) -> bool {
        self.semantics_complete
            && !self.projection_truncated
            && !self.has_partial_ax_diagnostic
            && self.total_semantic_nodes.is_none_or(|total| {
                usize::try_from(total).is_ok_and(|total| total <= self.controls.len())
            })
    }

    fn control_at(&self, element_index: usize) -> Option<&ControlEntry> {
        self.controls
            .iter()
            .find(|control| control.element_index == element_index)
    }

    pub(super) fn control_has_hidden_text(&self, element_index: usize) -> bool {
        self.control_at(element_index)
            .is_some_and(|control| control.content_suppressed)
    }

    fn ancestor_chain(&self, control: &ControlEntry) -> Vec<(String, Option<String>)> {
        const MAX_ANCESTOR_DEPTH: usize = 64;
        let mut chain = Vec::new();
        let mut visited = vec![control.element_index];
        let mut current = control.parent_index;
        while let Some(parent_index) = current {
            if chain.len() >= MAX_ANCESTOR_DEPTH || visited.contains(&parent_index) {
                chain.push(("__cycle".to_string(), None));
                break;
            }
            visited.push(parent_index);
            let Some(parent) = self.control_at(parent_index) else {
                chain.push(("__missing_parent".to_string(), None));
                break;
            };
            let parent_name = if (parent.role == "window" && parent.parent_index.is_none())
                || parent.content_suppressed
            {
                None
            } else {
                parent.raw_name.clone()
            };
            chain.push((parent.role.clone(), parent_name));
            current = parent.parent_index;
        }
        chain
    }

    fn count_matches(&self, locator: &ControlLocator) -> usize {
        self.controls
            .iter()
            .filter(|control| {
                control.role == locator.role
                    && control.raw_name.as_deref() == Some(locator.name.as_str())
                    && self.ancestor_chain(control) == locator.ancestors
            })
            .count()
    }

    pub(super) fn unique_locator_for_index(
        &self,
        element_index: usize,
    ) -> Result<ControlLocator, ControlMatchFailure> {
        if !self.tree_complete() {
            return Err(ControlMatchFailure::TreeIncomplete);
        }
        let control = self
            .control_at(element_index)
            .ok_or(ControlMatchFailure::Missing)?;
        if control.content_suppressed {
            return Err(ControlMatchFailure::HiddenText);
        }
        let Some(name) = control.raw_name.clone() else {
            return Err(ControlMatchFailure::Unnamed);
        };
        let locator = ControlLocator {
            role: control.role.clone(),
            name,
            ancestors: self.ancestor_chain(control),
        };
        if self.count_matches(&locator) != 1 {
            return Err(ControlMatchFailure::Ambiguous);
        }
        Ok(locator)
    }

    pub(super) fn resolve_unique_control(
        &self,
        locator: &ControlLocator,
        require_pressable: bool,
    ) -> Result<usize, ControlMatchFailure> {
        if !self.tree_complete() {
            return Err(ControlMatchFailure::TreeIncomplete);
        }
        let mut matched: Option<&ControlEntry> = None;
        for control in &self.controls {
            if control.role == locator.role
                && control.raw_name.as_deref() == Some(locator.name.as_str())
                && self.ancestor_chain(control) == locator.ancestors
            {
                if matched.is_some() {
                    return Err(ControlMatchFailure::Ambiguous);
                }
                matched = Some(control);
            }
        }
        let control = matched.ok_or(ControlMatchFailure::Missing)?;
        if control.content_suppressed {
            return Err(ControlMatchFailure::HiddenText);
        }
        if require_pressable && control.hidden {
            return Err(ControlMatchFailure::Hidden);
        }
        if control.disabled || (require_pressable && !control.enabled) {
            return Err(ControlMatchFailure::Disabled);
        }
        Ok(control.element_index)
    }

    /// Returns the deduplicated button names for `MacSequence.reversible_presses`
    /// only when this cached observation satisfies every client-visible requirement
    /// of the daemon's sequence executor. When in doubt, returns `None`.
    pub(super) fn sequence_reversible_presses(
        &self,
        req: &SequenceEligibilityRequest<'_>,
    ) -> Option<Vec<String>> {
        const MAX_SEQUENCE_NODES: usize = 96;
        if self.appshot_id != req.appshot_id
            || self.snapshot_id != req.snapshot_id
            || self.session_id.as_deref() != Some(req.session_id)
            || self.pid != Some(req.pid)
            || self.window_id != req.window_id
            || !(1..=128).contains(&req.appshot_id.len())
            || !(1..=128).contains(&req.snapshot_id.len())
            || !(1..=128).contains(&req.session_id.len())
        {
            return None;
        }
        if !self.tree_complete()
            || self.controls.is_empty()
            || self.controls.len() > MAX_SEQUENCE_NODES
        {
            return None;
        }
        let current_title = self.raw_title.as_deref()?;
        if !(1..=256).contains(&current_title.len()) || current_title == req.first_expected_title {
            return None;
        }
        if self.controls.iter().any(|control| {
            control.supports_editable_text
                || control.content_suppressed
                || matches!(
                    control.role.as_str(),
                    "text_field"
                        | "text_area"
                        | "search_field"
                        | "secure_text_field"
                        | "combo_box"
                        | "web_area"
                )
        }) {
            return None;
        }
        let mut reversible_presses = Vec::with_capacity(req.step_indices.len());
        for &element_index in req.step_indices {
            let node = self.controls.get(element_index)?;
            if node.element_index != element_index || node.role != "button" {
                return None;
            }
            let name = node.raw_name.as_deref()?;
            if name.trim().is_empty() || name.len() > 256 {
                return None;
            }
            if node.backend_ref.is_none()
                || !node.has_bounds
                || !node.has_click_action
                || !node.enabled
                || node.disabled
                || node.hidden
                || node.content_suppressed
            {
                return None;
            }
            let matches = self
                .controls
                .iter()
                .filter(|other| {
                    other.backend_ref == node.backend_ref
                        || (other.role == node.role && other.raw_name == node.raw_name)
                })
                .count();
            if matches != 1 {
                return None;
            }
            if !reversible_presses.iter().any(|existing| existing == name) {
                reversible_presses.push(name.to_string());
            }
        }
        (!reversible_presses.is_empty()).then_some(reversible_presses)
    }

    fn from_appshot(appshot: &AppShotEnvelope, pid_hint: Option<u32>) -> Option<Self> {
        let AppShotCapture::Desktop {
            app_id,
            window_id,
            title,
            semantic_projection,
            ..
        } = &appshot.capture
        else {
            return None;
        };
        let pid = pid_hint.or_else(|| {
            semantic_projection
                .pointer("/focused_app/pid")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
        });
        // A moved Sky cursor is not a change in the window.
        let image_sha256 = appshot
            .observation
            .as_ref()
            .and_then(|observation| observation.undrawn_frame_sha256.as_deref())
            .or(Some(appshot.image.sha256.trim()))
            .filter(|digest| !digest.is_empty())
            .map(ToOwned::to_owned);
        let controls = extract_controls(semantic_projection);
        let has_partial_ax_diagnostic = appshot.diagnostics.iter().any(|entry| {
            matches!(
                entry.code.as_str(),
                "AccessibilityTreeTimedOut"
                    | "AccessibilityTreeTruncated"
                    | "AccessibilityTreePartial"
                    | "AccessibilityTreeUnavailable"
                    | "AccessibilityUnavailable"
                    | "BrowserWebGapContent"
                    | "BrowserWebGapActions"
            )
        });
        Some(Self {
            appshot_id: appshot.appshot_id.clone(),
            snapshot_id: appshot.action_snapshot.snapshot_id.clone(),
            session_id: appshot.action_snapshot.session_id.clone(),
            pid,
            window_id: window_id.clone(),
            app_id: app_id.clone(),
            title: title
                .as_deref()
                .map(|raw| truncate_utf8_with_ellipsis(raw, MAX_LABEL_BYTES).0),
            raw_title: title.clone(),
            image_sha256,
            controls,
            total_semantic_nodes: appshot.coverage.total_semantic_nodes,
            semantics_complete: appshot.coverage.semantics_complete,
            projection_truncated: appshot.coverage.projection_truncated,
            has_partial_ax_diagnostic,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ControlEntry {
    element_index: usize,
    role: String,
    name: Option<String>,
    /// Exact, uncut name used to match controls and name sequence presses.
    raw_name: Option<String>,
    value: Option<String>,
    state_flags: Vec<String>,
    enabled: bool,
    disabled: bool,
    hidden: bool,
    content_suppressed: bool,
    supports_editable_text: bool,
    has_click_action: bool,
    has_bounds: bool,
    backend_ref: Option<String>,
    description_key: Option<String>,
    truncated: bool,
    /// Covers the full visible text and state, including what the reply cuts.
    content_key: u64,
    parent_index: Option<usize>,
    actionable: bool,
}

impl ControlEntry {
    fn same_content(&self, other: &Self) -> bool {
        self.content_key == other.content_key
    }

    fn has_state(&self, flag: &str) -> bool {
        self.state_flags.iter().any(|state| state == flag)
    }

    fn same_identity(&self, other: &Self) -> bool {
        self.role == other.role
            && self.name == other.name
            && (self.name.is_some() || self.description_key == other.description_key)
    }

    fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("element_index".into(), json!(self.element_index));
        obj.insert("role".into(), json!(self.role));
        if let Some(name) = &self.name {
            obj.insert("name".into(), json!(name));
        }
        if !self.content_suppressed
            && let Some(value) = &self.value
        {
            obj.insert("value".into(), json!(value));
        }
        obj.insert("state".into(), json!(self.state_flags));
        if self.content_suppressed {
            obj.insert("content_suppressed".into(), json!(true));
        }
        Value::Object(obj)
    }

    fn to_removed_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("previous_element_index".into(), json!(self.element_index));
        obj.insert("role".into(), json!(self.role));
        if let Some(name) = &self.name {
            obj.insert("name".into(), json!(name));
        }
        if !self.content_suppressed
            && let Some(value) = &self.value
        {
            obj.insert("value".into(), json!(value));
        }
        obj.insert("state".into(), json!(self.state_flags));
        if self.content_suppressed {
            obj.insert("content_suppressed".into(), json!(true));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PostActionTarget {
    pub(crate) appshot_id: String,
    pub(crate) snapshot_id: Option<String>,
    pub(crate) explicit_pid: Option<u32>,
    pub(crate) explicit_window_id: Option<String>,
    pub(crate) cross_window_note: Option<String>,
    /// The action ran under `background_only`, so its capture must too.
    pub(crate) background_only: bool,
}

pub(crate) fn is_uncertain_outcome_code(code: &str) -> bool {
    matches!(
        code,
        "CuaActionOutcomeUnknown" | "SKY_CUA_ACTION_OUTCOME_UNKNOWN"
    )
}

pub(crate) fn default_include_observation() -> bool {
    true
}

/// Remove the caller's `pid` and `window_id` and return why the action must be
/// refused when they do not describe the referenced observation.
pub(crate) fn take_window_check(
    service: &impl McpService,
    arguments: &mut Value,
    appshot_id: &str,
    snapshot_id: Option<&str>,
) -> Option<String> {
    let arguments = arguments.as_object_mut()?;
    let pid = arguments.remove("pid");
    let window_id = arguments.remove("window_id");
    if pid.is_none() && window_id.is_none() {
        return None;
    }

    let Some(observed) = service
        .desktop_observations()
        .and_then(|cache| cache.lookup(appshot_id, snapshot_id))
    else {
        return Some(
            "Nothing was sent: this connection has no record of the observation named by appshot_id, so pid and window_id cannot be checked. Call observe(surface=\"desktop\") and use its ids.".to_string(),
        );
    };
    let pid_matches = pid.is_none_or(|pid| pid.as_u64() == observed.pid.map(u64::from));
    let window_matches = window_id.is_none_or(|id| id.as_str() == Some(&observed.window_id));
    if pid_matches && window_matches {
        return None;
    }

    let owner = observed
        .pid
        .map_or_else(|| "unknown".to_string(), |pid| pid.to_string());
    Some(format!(
        "Nothing was sent: the observation named by appshot_id belongs to window_id {} (pid {owner}), not the pid and window_id given. Observe the intended window and use its ids.",
        observed.window_id
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostActionWaitPolicy {
    /// Completed action without a verified effect: poll briefly if unchanged.
    WaitForChange,
    /// Effect already verified or outcome uncertain: capture at most once.
    SingleCapture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WaitStats {
    pub(super) waited_ms: u64,
    pub(super) captures: usize,
}

pub(super) struct CaptureWindowSpec<'a> {
    pub(super) session_id: &'a str,
    pub(super) expected_pid: Option<u32>,
    pub(super) window_id: &'a str,
    pub(super) require_session_scoped: bool,
    pub(super) background_only: bool,
}

pub(super) struct CapturedWindow {
    pub(super) after: RecordedDesktopObservation,
    pub(super) capture_result: Box<AppShotCaptureResult>,
}

pub(super) enum SingleCaptureOutcome {
    Captured(Box<CapturedWindow>),
    Cancelled,
    Unavailable {
        reason: &'static str,
        code: Option<String>,
        message: String,
        attempted: bool,
    },
}

pub(super) enum WindowObserveOutcome {
    Captured {
        captured: Box<CapturedWindow>,
        comparison: Comparison,
        wait_stats: WaitStats,
    },
    Cancelled,
    Unavailable {
        reason: &'static str,
        code: Option<String>,
        message: String,
        stats: Option<WaitStats>,
    },
}

struct UpdateContext<'a> {
    model: &'a ModelSessionInfo,
    before: Option<&'a RecordedDesktopObservation>,
    wait_stats: WaitStats,
    cross_window_note: Option<&'a str>,
    raised: bool,
}

pub(super) fn attach_captured_observation(
    result: &mut Value,
    model: &ModelSessionInfo,
    before: Option<&RecordedDesktopObservation>,
    captured: &CapturedWindow,
    wait_stats: WaitStats,
    raised: bool,
) {
    let comparison = compare_observations(before, &captured.after);
    let ctx = UpdateContext {
        model,
        before,
        wait_stats,
        cross_window_note: None,
        raised,
    };
    apply_successful_update(result, &ctx, captured, &comparison);
}

pub(super) fn attach_unavailable_observation(
    result: &mut Value,
    reason: &str,
    code: Option<&str>,
    note: &str,
    stats: Option<WaitStats>,
) {
    apply_unavailable_note(result, reason, code, note, stats);
}

pub(super) fn observe_window_with_policy(
    service: &impl McpService,
    spec: &CaptureWindowSpec<'_>,
    before: Option<&RecordedDesktopObservation>,
    wait_policy: PostActionWaitPolicy,
    raises: &mut Vec<DiagnosticEntry>,
) -> WindowObserveOutcome {
    let phase_start_ms = service.now_ms();
    let should_wait = wait_policy == PostActionWaitPolicy::WaitForChange && before.is_some();

    let mut captures: usize = 0;
    let mut seen_pixel_only = false;

    let (latest_captured, latest_comparison) = loop {
        let elapsed_ms = service.now_ms().saturating_sub(phase_start_ms);
        let remaining_total_ms = FOLLOW_UP_BUDGET_MS.saturating_sub(elapsed_ms);
        let deadline_ms = u32::try_from(remaining_total_ms).unwrap_or(u32::MAX);

        let captured = match capture_exact_window(service, spec, deadline_ms, raises) {
            SingleCaptureOutcome::Captured(captured) => {
                captures += 1;
                captured
            }
            SingleCaptureOutcome::Cancelled => return WindowObserveOutcome::Cancelled,
            SingleCaptureOutcome::Unavailable {
                reason,
                code,
                message,
                attempted,
            } => {
                let stats = attempted.then(|| WaitStats {
                    waited_ms: service.now_ms().saturating_sub(phase_start_ms),
                    captures: captures + 1,
                });
                return WindowObserveOutcome::Unavailable {
                    reason,
                    code,
                    message,
                    stats,
                };
            }
        };

        let comparison = compare_observations(before, &captured.after);
        if !should_wait || comparison.title_changed || comparison.controls_changed {
            break (captured, comparison);
        }
        if seen_pixel_only {
            break (captured, comparison);
        }
        if comparison.pixels_changed == Some(true) {
            seen_pixel_only = true;
        }

        let extra_index = captures - 1;
        let Some(&pause_ms) = CHANGE_WAIT_PAUSES_MS.get(extra_index) else {
            break (captured, comparison);
        };
        let elapsed_ms = service.now_ms().saturating_sub(phase_start_ms);
        let remaining_wait_ms = CHANGE_WAIT_LIMIT_MS.saturating_sub(elapsed_ms);
        let remaining_total_ms = FOLLOW_UP_BUDGET_MS.saturating_sub(elapsed_ms);
        if remaining_wait_ms == 0 || remaining_total_ms == 0 {
            break (captured, comparison);
        }
        let sleep_ms = pause_ms.min(remaining_wait_ms).min(remaining_total_ms);
        if !service.sleep_cancellable_ms(sleep_ms) {
            return WindowObserveOutcome::Cancelled;
        }
        let after_pause_elapsed = service.now_ms().saturating_sub(phase_start_ms);
        if FOLLOW_UP_BUDGET_MS.saturating_sub(after_pause_elapsed) == 0 {
            break (captured, comparison);
        }
    };

    let wait_stats = WaitStats {
        waited_ms: service.now_ms().saturating_sub(phase_start_ms),
        captures,
    };
    WindowObserveOutcome::Captured {
        captured: latest_captured,
        comparison: latest_comparison,
        wait_stats,
    }
}

/// Captures a fresh exact-window AppShot on macOS after an action returns,
/// compares it against the cached baseline observation, and enriches `result`
/// in place without ever turning a completed action into an error or clearing
/// `isError` on an uncertain outcome.
pub(crate) fn attach_post_action_observation(
    service: &impl McpService,
    model: &ModelSessionInfo,
    include_observation: bool,
    wait_policy: PostActionWaitPolicy,
    target: PostActionTarget,
    mut result: Value,
) -> Value {
    let Some(session_id) = service.mac_session() else {
        return result;
    };
    if !include_observation || service.is_cancelled() {
        return result;
    }

    let mut raises = Vec::new();
    observe_after_action(
        service,
        model,
        &session_id,
        wait_policy,
        &target,
        &mut result,
        &mut raises,
    );
    report_raises(&mut result, &raises);
    result
}

/// Adds the observation update to `result`, and to `raises` every window raise
/// that the service reported to one of its looks.
fn observe_after_action(
    service: &impl McpService,
    model: &ModelSessionInfo,
    session_id: &str,
    wait_policy: PostActionWaitPolicy,
    target: &PostActionTarget,
    result: &mut Value,
    raises: &mut Vec<DiagnosticEntry>,
) {
    let before = service
        .desktop_observations()
        .and_then(|cache| cache.lookup(&target.appshot_id, target.snapshot_id.as_deref()));

    let expected_pid = target
        .explicit_pid
        .or_else(|| before.as_ref().and_then(|obs| obs.pid));
    let expected_window_id = target
        .explicit_window_id
        .clone()
        .or_else(|| before.as_ref().map(|obs| obs.window_id.clone()));
    let require_session_scoped = before.as_ref().is_some_and(|obs| obs.session_id.is_some())
        || (target.explicit_pid.is_some() && target.explicit_window_id.is_some());

    let Some(window_id) = expected_window_id else {
        apply_unavailable_note(
            result,
            "no_target_window",
            None,
            "Post-action observation unavailable: the target window was not recorded in this session; call observe(surface=\"desktop\") before the next action.",
            None,
        );
        return;
    };

    let spec = CaptureWindowSpec {
        session_id,
        expected_pid,
        window_id: &window_id,
        require_session_scoped,
        background_only: target.background_only,
    };

    match observe_window_with_policy(service, &spec, before.as_ref(), wait_policy, raises) {
        WindowObserveOutcome::Captured {
            captured,
            comparison,
            wait_stats,
        } => {
            let ctx = UpdateContext {
                model,
                before: before.as_ref(),
                wait_stats,
                cross_window_note: target.cross_window_note.as_deref(),
                raised: !raises.is_empty(),
            };
            apply_successful_update(result, &ctx, &captured, &comparison);
        }
        WindowObserveOutcome::Cancelled => {}
        WindowObserveOutcome::Unavailable {
            reason,
            code,
            message,
            stats,
        } => {
            apply_unavailable_note(result, reason, code.as_deref(), &message, stats);
        }
    }
}

pub(super) fn capture_exact_window(
    service: &impl McpService,
    spec: &CaptureWindowSpec<'_>,
    deadline_ms: u32,
    raises: &mut Vec<DiagnosticEntry>,
) -> SingleCaptureOutcome {
    let request = match build_capture_request(
        spec.session_id,
        spec.expected_pid,
        spec.window_id,
        spec.require_session_scoped,
        spec.background_only,
        deadline_ms,
    ) {
        Ok(request) => request,
        Err(message) => {
            return SingleCaptureOutcome::Unavailable {
                reason: "target_incomplete",
                code: None,
                message,
                attempted: false,
            };
        }
    };

    if service.is_cancelled() {
        return SingleCaptureOutcome::Cancelled;
    }

    let response = match service.call_cancellable_read(&request) {
        Ok(response) => response,
        Err(error) => {
            if service.is_cancelled() {
                return SingleCaptureOutcome::Cancelled;
            }
            // The transport's text describes this read, not the finished action.
            let reason = match classify_failure_reason(None, &error.to_string()) {
                "window_closed" => "capture_failed",
                reason => reason,
            };
            return SingleCaptureOutcome::Unavailable {
                reason,
                code: None,
                message: unavailable_text(reason, None, "the service did not answer the look"),
                attempted: true,
            };
        }
    };

    match response {
        ServiceResponse::AppShotCapture {
            result: capture_result,
        } => {
            let Some(appshot) = capture_result.appshot.as_deref() else {
                return SingleCaptureOutcome::Unavailable {
                    reason: "capture_failed",
                    code: None,
                    message: "Post-action observation response omitted its AppShot envelope; call observe(surface=\"desktop\") before the next action.".to_string(),
                    attempted: true,
                };
            };
            raises.extend(
                appshot
                    .diagnostics
                    .iter()
                    .filter(|entry| entry.code == WINDOW_RAISED)
                    .cloned(),
            );
            let Some(after) =
                RecordedDesktopObservation::from_appshot(appshot, capture_result.application.pid)
            else {
                return SingleCaptureOutcome::Unavailable {
                    reason: "capture_failed",
                    code: None,
                    message: "Post-action observation returned a non-desktop capture; call observe(surface=\"desktop\") before the next action.".to_string(),
                    attempted: true,
                };
            };

            if let Some(cache) = service.desktop_observations() {
                cache.record_capture_result(&capture_result);
            }

            let window_mismatch = after.window_id != spec.window_id
                || (spec.expected_pid.is_some()
                    && after.pid.is_some()
                    && spec.expected_pid != after.pid);
            if window_mismatch {
                let message = format!(
                    "Post-action observation returned a different window (window_id={}) than the targeted window (window_id={}); another window may have opened or replaced it. Call observe(surface=\"desktop\") to choose the target before continuing.",
                    after.window_id, spec.window_id
                );
                return SingleCaptureOutcome::Unavailable {
                    reason: "different_window",
                    code: None,
                    message,
                    attempted: true,
                };
            }

            SingleCaptureOutcome::Captured(Box::new(CapturedWindow {
                after,
                capture_result,
            }))
        }
        ServiceResponse::Error { code, message, .. } => {
            if code == "Cancelled" || code == "SKY_CUA_TURN_CANCELLED" || service.is_cancelled() {
                return SingleCaptureOutcome::Cancelled;
            }
            let reason = classify_failure_reason(Some(&code), &message);
            let note = unavailable_text(reason, Some(&code), &message);
            SingleCaptureOutcome::Unavailable {
                reason,
                code: Some(code),
                message: note,
                attempted: true,
            }
        }
        _ => SingleCaptureOutcome::Unavailable {
            reason: "capture_failed",
            code: None,
            message: "Post-action observation returned an unexpected response; call observe(surface=\"desktop\") before the next action.".to_string(),
            attempted: true,
        },
    }
}

fn build_capture_request(
    session_id: &str,
    pid: Option<u32>,
    window_id: &str,
    require_session_scoped: bool,
    background_only: bool,
    deadline_ms: u32,
) -> Result<ServiceRequest, String> {
    let request_id = format!("post-action-{}", uuid::Uuid::new_v4());
    let flags = AppShotCaptureFlags {
        include_ax_text: true,
    };
    let valid_mac_window_id = window_id
        .parse::<u32>()
        .is_ok_and(|id| id > 0 && id.to_string() == window_id);
    let valid_mac_pid = pid.filter(|value| (1..=i32::MAX as u32).contains(value));

    if let Some(pid) = valid_mac_pid
        && valid_mac_window_id
    {
        return Ok(ServiceRequest::MacAppShot {
            context: CuaRequestContext {
                session_id: session_id.to_string(),
                turn_id: request_id.clone(),
                appshot_id: None,
                deadline_ms: Some(deadline_ms),
            },
            request_id,
            target: Some(MacWindowTarget {
                pid,
                window_id: window_id.to_string(),
            }),
            frontmost: false,
            flags,
            background_only,
        });
    }

    // Only the exact-window request can promise to take no presence hold.
    if require_session_scoped || background_only {
        return Err(
            "Post-action observation unavailable: exact PID and numeric window ID are required to keep session scoping; call observe(surface=\"desktop\") before the next action."
                .to_string(),
        );
    }

    Ok(ServiceRequest::AppShotCapture {
        request_id,
        target: Some(WindowTarget {
            pid,
            window_id: Some(window_id.to_string()),
            ..Default::default()
        }),
        frontmost: false,
        flags,
    })
}

fn classify_failure_reason(code: Option<&str>, message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if matches!(
        code,
        Some("WindowNotFound" | "TargetNotFound" | "SKY_CUA_TARGET_UNAVAILABLE")
    ) || lower.contains("closed")
        || lower.contains("no desktop window matched")
        || lower.contains("no matching window")
        || lower.contains("does not belong to the requested pid")
        || lower.contains("window not found")
        || lower.contains("no longer exists")
        || lower.contains("owner disappeared")
    {
        return "window_closed";
    }
    if code.is_some_and(|c| {
        c == "SKY_CUA_DEADLINE_EXCEEDED"
            || c.contains("Timeout")
            || c.contains("TimedOut")
            || c.contains("Deadline")
    }) || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline")
    {
        return "timed_out";
    }
    "capture_failed"
}

fn unavailable_text(reason: &str, code: Option<&str>, message: &str) -> String {
    let code_suffix = code.map(|value| format!(" ({value})")).unwrap_or_default();
    let detail = truncate_utf8_with_ellipsis(message.trim(), MAX_VALUE_BYTES).0;
    match reason {
        "window_closed" => format!(
            "Post-action observation unavailable{code_suffix}: target window closed or is no longer available ({detail}). Do not assume another window is the target; call list_resources(surface=\"desktop\", resource=\"windows\") or observe(surface=\"desktop\") before continuing."
        ),
        "timed_out" => format!(
            "Post-action observation timed out{code_suffix} ({detail}); call observe(surface=\"desktop\") before the next action."
        ),
        _ => format!(
            "Post-action observation failed{code_suffix} ({detail}); call observe(surface=\"desktop\") before the next action."
        ),
    }
}

fn apply_unavailable_note(
    result: &mut Value,
    reason: &str,
    code: Option<&str>,
    note: &str,
    stats: Option<WaitStats>,
) {
    append_result_text(result, note);
    let mut update = serde_json::Map::new();
    update.insert("available".into(), json!(false));
    update.insert("reason".into(), json!(reason));
    if let Some(code) = code {
        update.insert("code".into(), json!(code));
    }
    if let Some(stats) = stats {
        update.insert("waited_ms".into(), json!(stats.waited_ms));
        update.insert("captures".into(), json!(stats.captures));
    }
    update.insert("message".into(), json!(note));
    insert_observation_update(result, Value::Object(update));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateMode {
    Diff,
    CurrentList,
}

#[derive(Debug, Clone)]
struct ChangedControl {
    current: ControlEntry,
    previous_name: Option<Option<String>>,
    previous_value: Option<Option<String>>,
    previous_state: Option<Vec<String>>,
}

impl ChangedControl {
    fn to_json(&self) -> Value {
        let mut value = self.current.to_json();
        if let Some(obj) = value.as_object_mut() {
            if let Some(prev_name) = &self.previous_name {
                obj.insert("previous_name".into(), json!(prev_name));
            }
            if !self.current.content_suppressed
                && let Some(prev_value) = &self.previous_value
            {
                obj.insert("previous_value".into(), json!(prev_value));
            }
            if let Some(prev_state) = &self.previous_state {
                obj.insert("previous_state".into(), json!(prev_state));
            }
        }
        value
    }
}

pub(super) struct Comparison {
    mode: UpdateMode,
    list_reason: Option<&'static str>,
    pub(super) status: &'static str,
    pub(super) title_changed: bool,
    previous_title: Option<String>,
    pub(super) controls_changed: bool,
    pub(super) pixels_changed: Option<bool>,
    added: Vec<ControlEntry>,
    removed: Vec<ControlEntry>,
    changed: Vec<ChangedControl>,
}

fn compare_observations(
    before: Option<&RecordedDesktopObservation>,
    after: &RecordedDesktopObservation,
) -> Comparison {
    let Some(before) = before else {
        return Comparison {
            mode: UpdateMode::CurrentList,
            list_reason: Some("no_baseline"),
            status: "observed",
            title_changed: false,
            previous_title: None,
            controls_changed: false,
            pixels_changed: None,
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
        };
    };

    let title_changed = before.raw_title != after.raw_title;
    let pixels_changed = match (&before.image_sha256, &after.image_sha256) {
        (Some(prev), Some(next)) => Some(prev != next),
        _ => None,
    };

    let before_map: BTreeMap<usize, &ControlEntry> = before
        .controls
        .iter()
        .map(|control| (control.element_index, control))
        .collect();
    let after_map: BTreeMap<usize, &ControlEntry> = after
        .controls
        .iter()
        .map(|control| (control.element_index, control))
        .collect();

    let mut changed = Vec::new();
    let mut unmatched_before: BTreeMap<usize, &ControlEntry> = BTreeMap::new();
    let mut unmatched_after: BTreeMap<usize, &ControlEntry> = BTreeMap::new();

    for (&index, &prev) in &before_map {
        match after_map.get(&index) {
            Some(&curr) if prev.same_content(curr) => {}
            Some(&curr) if prev.same_identity(curr) => {
                changed.push(build_changed_control(prev, curr));
            }
            _ => {
                unmatched_before.insert(index, prev);
            }
        }
    }
    for (&index, &curr) in &after_map {
        match before_map.get(&index) {
            Some(&prev) if prev.same_content(curr) || prev.same_identity(curr) => {}
            _ => {
                unmatched_after.insert(index, curr);
            }
        }
    }

    let indices_shifted = unmatched_before.values().any(|prev| {
        unmatched_after.values().any(|curr| {
            curr.element_index != prev.element_index
                && (prev.same_content(curr) || prev.same_identity(curr))
        })
    });

    let mut added = Vec::new();
    let mut removed = Vec::new();

    if !indices_shifted {
        for (&index, &prev) in &unmatched_before {
            match unmatched_after.get(&index) {
                Some(&curr) if prev.role == curr.role => {
                    changed.push(build_changed_control(prev, curr));
                }
                _ => removed.push(prev.clone()),
            }
        }
        for (&index, &curr) in &unmatched_after {
            let paired_rename = unmatched_before
                .get(&index)
                .is_some_and(|prev| prev.role == curr.role);
            if !paired_rename {
                added.push(curr.clone());
            }
        }
        changed.sort_by_key(|entry| entry.current.element_index);
    }

    let total_changes = added.len() + removed.len() + changed.len();
    let controls_changed = indices_shifted || total_changes > 0;
    let large_change = total_changes > MAX_DIFF_CHANGES
        || (total_changes >= LARGE_CHANGE_MIN_COUNT
            && total_changes * 2 >= after.controls.len().max(1));

    let (mode, list_reason) = if indices_shifted {
        (UpdateMode::CurrentList, Some("indices_shifted"))
    } else if large_change {
        (UpdateMode::CurrentList, Some("large_change"))
    } else {
        (UpdateMode::Diff, None)
    };

    let status = if controls_changed || title_changed || pixels_changed == Some(true) {
        "changed"
    } else {
        "unchanged"
    };

    Comparison {
        mode,
        list_reason,
        status,
        title_changed,
        previous_title: if title_changed {
            before.title.clone()
        } else {
            None
        },
        controls_changed,
        pixels_changed,
        added,
        removed,
        changed,
    }
}

/// Orders the current controls by how useful they are to the next decision, so
/// the size limit cuts background controls before anything the action revealed.
/// Each entry says whether the control is new or changed since `before`.
fn rank_controls<'a>(
    before: Option<&RecordedDesktopObservation>,
    after: &'a RecordedDesktopObservation,
) -> Vec<(&'a ControlEntry, bool)> {
    let mut known: HashMap<u64, usize> = HashMap::new();
    for control in before.into_iter().flat_map(|before| &before.controls) {
        *known.entry(control.content_key).or_default() += 1;
    }

    // Parents come before their children in the projection.
    let mut in_layer: HashMap<usize, bool> = HashMap::new();
    let mut ranked: Vec<(u8, &ControlEntry, bool)> = after
        .controls
        .iter()
        .map(|control| {
            let layer = matches!(control.role.as_str(), "dialog" | "popover" | "menu")
                || control
                    .parent_index
                    .and_then(|parent| in_layer.get(&parent).copied())
                    .unwrap_or(false);
            in_layer.insert(control.element_index, layer);

            let fresh = before.is_some()
                && match known.get_mut(&control.content_key) {
                    Some(count) if *count > 0 => {
                        *count -= 1;
                        false
                    }
                    _ => true,
                };
            let visible = !control.has_state("offscreen");
            let rank = if control.has_state("focused") || (fresh && layer) {
                0
            } else if fresh && visible {
                1
            } else if layer {
                2
            } else if control.actionable && visible {
                3
            } else if fresh || visible {
                4
            } else {
                5
            };
            (rank, control, fresh)
        })
        .collect();
    ranked.sort_by_key(|(rank, control, _)| (*rank, control.element_index));
    ranked
        .into_iter()
        .map(|(_, control, fresh)| (control, fresh))
        .collect()
}

fn build_changed_control(prev: &ControlEntry, curr: &ControlEntry) -> ChangedControl {
    let previous_name = (prev.name != curr.name).then(|| prev.name.clone());
    let previous_value =
        (!prev.content_suppressed && !curr.content_suppressed && prev.value != curr.value)
            .then(|| prev.value.clone());
    let previous_state = (prev.state_flags != curr.state_flags).then(|| prev.state_flags.clone());
    ChangedControl {
        current: curr.clone(),
        previous_name,
        previous_value,
        previous_state,
    }
}

fn collect_image_fallback_reasons(
    comparison: &Comparison,
    has_baseline: bool,
    capture_result: &AppShotCaptureResult,
    appshot: &AppShotEnvelope,
    after: &RecordedDesktopObservation,
) -> (Vec<&'static str>, bool) {
    let mut reasons: Vec<&'static str> = Vec::new();
    let mut push_unique = |reason: &'static str| {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    };

    if capture_result.ax_status == AppShotAccessibilityStatus::Unavailable {
        push_unique("accessibility_unavailable");
    }
    if appshot
        .diagnostics
        .iter()
        .any(|entry| entry.code == "AccessibilityTreeTimedOut")
    {
        push_unique("accessibility_timed_out");
    }
    let ax_partial_diag = appshot.diagnostics.iter().any(|entry| {
        matches!(
            entry.code.as_str(),
            "AccessibilityTreeTruncated"
                | "AccessibilityTreePartial"
                | "AccessibilityTreeUnavailable"
                | "AccessibilityUnavailable"
                | "BrowserWebGapContent"
                | "BrowserWebGapActions"
        )
    });
    if !appshot.coverage.semantics_complete || ax_partial_diag {
        push_unique("accessibility_partial");
    }
    if appshot.coverage.projection_truncated {
        push_unique("projection_truncated");
    }

    if appshot.consistency == AppShotConsistency::ChangedDuringCapture {
        push_unique("changed_during_capture");
    }
    if appshot.diagnostics.iter().any(|entry| {
        if entry.code == "DesktopCaptureFenceUnavailable" {
            return false;
        }
        let lower = entry.code.to_ascii_lowercase();
        matches!(
            entry.code.as_str(),
            "DesktopTargetChangedDuringCapture" | "CaptureChangedDuringCapture"
        ) || lower.contains("disagree")
            || lower.contains("mismatch")
            || lower.contains("torn")
    }) {
        push_unique("pixels_accessibility_may_disagree");
    }

    let mut focus_changed = false;

    if let Some(observation) = &appshot.observation {
        for cause in &observation.causes {
            match cause {
                ObservationCause::FrameFenceUnavailable
                | ObservationCause::SemanticsUnconfirmed => {}
                ObservationCause::FrameUnconfirmed
                    if observation.undrawn_frame_sha256.is_some() => {}
                ObservationCause::SemanticsUnavailable => push_unique("accessibility_unavailable"),
                ObservationCause::SemanticsPartial => push_unique("accessibility_partial"),
                ObservationCause::EffectUnconfirmed => push_unique("effect_unconfirmed"),
                ObservationCause::FrameChanged
                | ObservationCause::FrameUnconfirmed
                | ObservationCause::SemanticsChanged => {
                    push_unique("pixels_accessibility_may_disagree");
                }
                ObservationCause::AttachmentsChanged | ObservationCause::AttachmentsUnconfirmed => {
                    push_unique("attachments_changed");
                }
                ObservationCause::FocusChanged => {
                    focus_changed = true;
                    push_unique("window_state_changed");
                }
                ObservationCause::WindowChanged
                | ObservationCause::DisplaysChanged
                | ObservationCause::OwnerChanged
                | ObservationCause::AuthorityChanged
                | ObservationCause::ServiceChanged => {
                    push_unique("window_state_changed");
                }
            }
        }
    }

    if has_baseline && !comparison.controls_changed && !comparison.title_changed {
        match comparison.pixels_changed {
            Some(true) => push_unique("pixels_changed_without_control_change"),
            None => push_unique("image_digest_unavailable"),
            Some(false) => {}
        }
    } else if !has_baseline && after.controls.is_empty() {
        push_unique("no_controls_available");
    }

    (reasons, focus_changed)
}

fn apply_successful_update(
    result: &mut Value,
    ctx: &UpdateContext<'_>,
    captured: &CapturedWindow,
    comparison: &Comparison,
) {
    let model = ctx.model;
    let before = ctx.before;
    let after = &captured.after;
    let capture_result = captured.capture_result.as_ref();
    let cross_window_note = ctx.cross_window_note;
    let wait_stats = ctx.wait_stats;
    let Some(appshot) = capture_result.appshot.as_deref() else {
        return;
    };
    let (image_reasons, focus_changed) = collect_image_fallback_reasons(
        comparison,
        before.is_some(),
        capture_result,
        appshot,
        after,
    );
    let image_needed = !image_reasons.is_empty();

    let mut image_attached = false;
    let mut image_error: Option<String> = None;
    if image_needed && model.can_receive_images() {
        match std::fs::read(&capture_result.image.path) {
            Ok(bytes) => {
                use base64::Engine as _;
                let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                if let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) {
                    content.push(json!({
                        "type": "image",
                        "data": encoded,
                        "mimeType": capture_result.image.mime_type,
                    }));
                    image_attached = true;
                }
            }
            Err(error) => {
                image_error = Some(error.to_string());
            }
        }
    }

    let mut text = String::new();
    let header_status = match comparison.list_reason {
        Some("indices_shifted") => "changed; indices shifted, showing current controls",
        Some("large_change") => "changed; large change, showing current controls",
        Some("no_baseline") => "no baseline cached, showing current controls",
        _ => comparison.status,
    };
    let _ = write!(
        text,
        "Observation update ({header_status}): appshot_id={} snapshot_id={}",
        after.appshot_id, after.snapshot_id
    );
    if let Some(pid) = after.pid {
        let _ = write!(text, " pid={pid}");
    }
    let _ = write!(text, " window_id={}", after.window_id);
    if let Some(title) = &after.title {
        let _ = write!(text, " title={title:?}");
        if comparison.title_changed
            && let Some(prev_title) = &comparison.previous_title
        {
            let _ = write!(text, " (was {prev_title:?})");
        }
    } else if comparison.title_changed
        && let Some(prev_title) = &comparison.previous_title
    {
        let _ = write!(text, " title=none (was {prev_title:?})");
    }

    if let Some(note) = cross_window_note {
        let _ = write!(text, "\n{note}");
    }
    if focus_changed {
        text.push_str(
            "\nWindow note: focus changed; another window may have opened or come forward. Call observe(surface=\"desktop\") if you need to target it.",
        );
    }

    let daemon_omitted = after
        .total_semantic_nodes
        .and_then(|total| usize::try_from(total).ok())
        .map_or(0, |total| total.saturating_sub(after.controls.len()));
    let mut omitted_controls = daemon_omitted;
    let mut any_truncated = after.controls.iter().any(|c| c.truncated)
        || appshot.coverage.projection_truncated
        || daemon_omitted > 0;

    let mut shown_controls_json: Vec<Value> = Vec::new();
    let mut added_json: Vec<Value> = Vec::new();
    let mut removed_json: Vec<Value> = Vec::new();
    let mut changed_json: Vec<Value> = Vec::new();

    match comparison.mode {
        UpdateMode::CurrentList => {
            let mut lines: BTreeMap<usize, (String, Value)> = BTreeMap::new();
            let mut body_bytes = 0usize;
            for (control, fresh) in rank_controls(before, after)
                .into_iter()
                .take(MAX_COMPACT_LIST_CONTROLS)
            {
                let mut line = format_control_line(control, false);
                let mut value = control.to_json();
                if fresh {
                    line.push_str(" (new or changed)");
                    value["new_or_changed"] = json!(true);
                }
                if text.len() + body_bytes + line.len() + 256 > MAX_OBSERVATION_TEXT_BYTES {
                    break;
                }
                body_bytes += line.len();
                lines.insert(control.element_index, (line, value));
            }
            let shown = lines.len();
            omitted_controls += after.controls.len().saturating_sub(shown);
            let mut body = String::with_capacity(body_bytes);
            for (line, value) in lines.into_values() {
                body.push_str(&line);
                shown_controls_json.push(value);
            }
            let total = after
                .total_semantic_nodes
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(after.controls.len())
                .max(after.controls.len());
            if shown > 0 {
                let _ = write!(text, "\nCurrent controls ({shown} of {total}):");
                text.push_str(&body);
            } else {
                text.push_str("\nCurrent controls: none.");
            }
        }
        UpdateMode::Diff => {
            if comparison.controls_changed {
                if !comparison.changed.is_empty() {
                    text.push_str("\nChanged controls:");
                    for (idx, item) in comparison.changed.iter().enumerate() {
                        let line = format_changed_line(item);
                        if text.len() + line.len() + 256 > MAX_OBSERVATION_TEXT_BYTES {
                            omitted_controls += comparison.changed.len() - idx;
                            any_truncated = true;
                            break;
                        }
                        text.push_str(&line);
                        changed_json.push(item.to_json());
                    }
                }
                if !comparison.added.is_empty() {
                    text.push_str("\nAdded controls:");
                    for (idx, item) in comparison.added.iter().enumerate() {
                        let line = format_control_line(item, false);
                        if text.len() + line.len() + 256 > MAX_OBSERVATION_TEXT_BYTES {
                            omitted_controls += comparison.added.len() - idx;
                            any_truncated = true;
                            break;
                        }
                        text.push_str(&line);
                        added_json.push(item.to_json());
                    }
                }
                if !comparison.removed.is_empty() {
                    text.push_str("\nRemoved controls (indices no longer valid):");
                    for (idx, item) in comparison.removed.iter().enumerate() {
                        let line = format_control_line(item, true);
                        if text.len() + line.len() + 256 > MAX_OBSERVATION_TEXT_BYTES {
                            omitted_controls += comparison.removed.len() - idx;
                            any_truncated = true;
                            break;
                        }
                        text.push_str(&line);
                        removed_json.push(item.to_removed_json());
                    }
                }
            } else if comparison.title_changed {
                text.push_str("\nWindow title changed (no control changes detected).");
            } else if comparison.pixels_changed == Some(true) {
                if image_attached {
                    text.push_str(
                        "\nNo control changes detected, but pixels changed (image attached).",
                    );
                } else if !model.can_receive_images() {
                    text.push_str(
                        "\nNo control changes detected, but pixels changed (image omitted because the active model does not support images).",
                    );
                } else if let Some(err) = &image_error {
                    let _ = write!(
                        text,
                        "\nNo control changes detected, but pixels changed (image attachment failed: {err})."
                    );
                } else {
                    text.push_str("\nNo control changes detected, but pixels changed.");
                }
            } else if comparison.pixels_changed == Some(false) && !image_needed {
                if wait_stats.waited_ms > 0 || wait_stats.captures > 1 {
                    let noun = if wait_stats.captures == 1 {
                        "capture"
                    } else {
                        "captures"
                    };
                    let _ = write!(
                        text,
                        "\nNothing visible changed after {} ms ({} {noun}; controls and image digest unchanged; no image attached).",
                        wait_stats.waited_ms, wait_stats.captures
                    );
                } else {
                    text.push_str(
                        "\nNothing visible changed (controls and image digest unchanged; no image attached).",
                    );
                }
            } else if wait_stats.waited_ms > 0 || wait_stats.captures > 1 {
                let noun = if wait_stats.captures == 1 {
                    "capture"
                } else {
                    "captures"
                };
                let _ = write!(
                    text,
                    "\nNo control changes detected after {} ms ({} {noun}).",
                    wait_stats.waited_ms, wait_stats.captures
                );
            } else {
                text.push_str("\nNo control changes detected.");
            }
        }
    }

    let only_pixels_changed_reason = image_reasons.len() == 1
        && image_reasons[0] == "pixels_changed_without_control_change"
        && comparison.mode == UpdateMode::Diff
        && !comparison.controls_changed
        && !comparison.title_changed;
    if image_needed && !only_pixels_changed_reason {
        let reasons_list = image_reasons.join(", ");
        if image_attached {
            let _ = write!(
                text,
                "\nImage attached because controls alone may not explain the result ({reasons_list})."
            );
        } else if !model.can_receive_images() {
            let _ = write!(
                text,
                "\nImage omitted because the active model does not support images ({reasons_list})."
            );
        } else if let Some(err) = &image_error {
            let _ = write!(
                text,
                "\nImage needed ({reasons_list}) but attachment failed: {err}."
            );
        }
    }

    if omitted_controls > 0 || any_truncated {
        any_truncated = true;
        if omitted_controls > 0 {
            let _ = write!(
                text,
                "\nOmitted {omitted_controls} control(s) to keep the reply bounded; call observe(surface=\"desktop\", element_query=...) to inspect the rest."
            );
        } else {
            text.push_str(
                "\nSome long text was truncated to keep the reply bounded; call observe(surface=\"desktop\") to inspect full values.",
            );
        }
    }

    append_result_text(result, &text);

    let mut update = serde_json::Map::new();
    update.insert("available".into(), json!(true));
    update.insert("status".into(), json!(comparison.status));
    update.insert(
        "mode".into(),
        json!(match comparison.mode {
            UpdateMode::Diff => "diff",
            UpdateMode::CurrentList => "current_list",
        }),
    );
    if let Some(reason) = comparison.list_reason {
        update.insert("list_reason".into(), json!(reason));
    }
    update.insert("appshot_id".into(), json!(after.appshot_id));
    update.insert("snapshot_id".into(), json!(after.snapshot_id));
    if let Some(pid) = after.pid {
        update.insert("pid".into(), json!(pid));
    }
    update.insert("window_id".into(), json!(after.window_id));
    update.insert("app_id".into(), json!(after.app_id));
    if let Some(title) = &after.title {
        update.insert("title".into(), json!(title));
    }
    if comparison.title_changed {
        update.insert("title_changed".into(), json!(true));
        if let Some(prev) = &comparison.previous_title {
            update.insert("previous_title".into(), json!(prev));
        }
    }
    if let Some(pixels_changed) = comparison.pixels_changed {
        update.insert("pixels_changed".into(), json!(pixels_changed));
    }
    update.insert(
        "controls_changed".into(),
        json!(comparison.controls_changed),
    );
    update.insert("image_attached".into(), json!(image_attached));
    if !image_reasons.is_empty() {
        update.insert("image_reasons".into(), json!(image_reasons));
    }
    if let Some(err) = image_error {
        update.insert("image_error".into(), json!(err));
    }
    match comparison.mode {
        UpdateMode::Diff => {
            update.insert("added".into(), Value::Array(added_json));
            update.insert("removed".into(), Value::Array(removed_json));
            update.insert("changed".into(), Value::Array(changed_json));
        }
        UpdateMode::CurrentList => {
            update.insert("controls".into(), Value::Array(shown_controls_json));
        }
    }
    update.insert("omitted_controls".into(), json!(omitted_controls));
    update.insert("truncated".into(), json!(any_truncated));
    update.insert("waited_ms".into(), json!(wait_stats.waited_ms));
    update.insert("captures".into(), json!(wait_stats.captures));
    if focus_changed || ctx.raised {
        update.insert("window_order_or_focus_changed".into(), json!(true));
    }

    insert_observation_update(result, Value::Object(update));
}

fn format_control_line(control: &ControlEntry, removed: bool) -> String {
    let mut line = String::new();
    if removed {
        let _ = write!(
            line,
            "\n- [old {}] role={}",
            control.element_index, control.role
        );
    } else {
        let _ = write!(
            line,
            "\n- [{}] role={}",
            control.element_index, control.role
        );
    }
    if let Some(name) = &control.name {
        let _ = write!(line, " name={name:?}");
    }
    if control.content_suppressed {
        line.push_str(" content_suppressed=true");
    } else if let Some(value) = &control.value {
        let _ = write!(line, " value={value:?}");
    }
    if !control.state_flags.is_empty() {
        let _ = write!(line, " state={}", control.state_flags.join(","));
    }
    line
}

fn format_changed_line(item: &ChangedControl) -> String {
    let mut line = format_control_line(&item.current, false);
    let mut prev_parts = Vec::new();
    if let Some(prev_name) = &item.previous_name {
        match prev_name {
            Some(name) => prev_parts.push(format!("name={name:?}")),
            None => prev_parts.push("name=none".to_string()),
        }
    }
    if !item.current.content_suppressed
        && let Some(prev_value) = &item.previous_value
    {
        match prev_value {
            Some(val) => prev_parts.push(format!("value={val:?}")),
            None => prev_parts.push("value=none".to_string()),
        }
    }
    if let Some(prev_state) = &item.previous_state {
        if prev_state.is_empty() {
            prev_parts.push("state=none".to_string());
        } else {
            prev_parts.push(format!("state={}", prev_state.join(",")));
        }
    }
    if !prev_parts.is_empty() {
        let _ = write!(line, " (was {})", prev_parts.join(" "));
    }
    line
}

fn append_result_text(result: &mut Value, addition: &str) {
    if addition.is_empty() {
        return;
    }
    if let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) {
        if let Some(first_text) = content
            .first()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|block| block.get("text"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        {
            let combined = if first_text.is_empty() {
                addition.to_string()
            } else {
                format!("{first_text}\n{addition}")
            };
            content[0]["text"] = Value::String(combined);
            return;
        }
        content.insert(0, json!({"type": "text", "text": addition}));
    }
}

/// Adds raises to the diagnostics of the action, which a checked press nests in
/// its `outcome`.
pub(super) fn report_raises(result: &mut Value, raises: &[DiagnosticEntry]) {
    if raises.is_empty() {
        return;
    }
    let lines: Vec<String> = raises
        .iter()
        .map(|entry| format!("{}: {}", entry.code, entry.message))
        .collect();
    append_result_text(result, &lines.join("\n"));
    let Some(structured) = result.get_mut("structuredContent") else {
        return;
    };
    let outcome = if structured.get("outcome").is_some() {
        &mut structured["outcome"]
    } else {
        structured
    };
    if let Some(outcome) = outcome.as_object_mut()
        && let Some(diagnostics) = outcome
            .entry("diagnostics")
            .or_insert_with(|| json!([]))
            .as_array_mut()
    {
        diagnostics.extend(raises.iter().map(|entry| json!(entry)));
    }
}

fn insert_observation_update(result: &mut Value, update: Value) {
    if let Some(structured) = result
        .get_mut("structuredContent")
        .and_then(Value::as_object_mut)
    {
        structured.insert("observation_update".to_string(), update);
    }
}

fn extract_controls(semantic_projection: &Value) -> Vec<ControlEntry> {
    let Some(elements) = semantic_projection
        .get("elements")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    elements.iter().filter_map(extract_control).collect()
}

fn extract_control(element: &Value) -> Option<ControlEntry> {
    let element_index = element
        .get("element_index")
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())?;
    let role = element
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();

    let raw_states: Vec<String> = element
        .get("state_flags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    let has_password_flag = raw_states.iter().any(|flag| {
        flag.eq_ignore_ascii_case("password") || flag.eq_ignore_ascii_case("protection_unknown")
    });
    let enabled = raw_states
        .iter()
        .any(|flag| flag.eq_ignore_ascii_case("enabled"));
    let disabled = raw_states
        .iter()
        .any(|flag| flag.eq_ignore_ascii_case("disabled"));
    let hidden = raw_states.iter().any(|flag| {
        flag.eq_ignore_ascii_case("offscreen")
            || flag.eq_ignore_ascii_case("hidden")
            || flag.eq_ignore_ascii_case("invisible")
    });
    let supports_editable_text = element
        .get("supports_editable_text")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let semantic_actions = element.get("semantic_actions").and_then(Value::as_array);
    let has_click_action = semantic_actions.is_some_and(|actions| {
        actions
            .iter()
            .any(|action| action.as_str() == Some("click"))
    });
    let has_bounds = element.get("bounds").is_some_and(Value::is_object);
    let backend_ref = element
        .get("backend_ref")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let role_lower = role.to_ascii_lowercase();
    let is_password_role = role_lower.contains("password") || role_lower.contains("secure");
    let description_is_secure = element
        .get("description")
        .and_then(Value::as_str)
        .is_some_and(|desc| desc.contains("AXSecureTextField"));
    let text_suppressed = element
        .get("text")
        .and_then(|text| text.get("content_suppressed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let content_suppressed =
        has_password_flag || is_password_role || description_is_secure || text_suppressed;

    let mut hasher = DefaultHasher::new();
    role.hash(&mut hasher);
    element
        .get("name")
        .and_then(Value::as_str)
        .hash(&mut hasher);
    raw_states.hash(&mut hasher);
    content_suppressed.hash(&mut hasher);
    if !content_suppressed {
        extract_visible_value(element).hash(&mut hasher);
        // The service may cut long text itself. Its length still shows an edit.
        element
            .pointer("/text/character_count")
            .and_then(Value::as_i64)
            .hash(&mut hasher);
    }
    let content_key = hasher.finish();

    let mut state_flags = Vec::new();
    for flag in raw_states {
        if !state_flags.contains(&flag) {
            state_flags.push(flag);
        }
        if state_flags.len() >= MAX_STATE_FLAGS {
            break;
        }
    }

    let mut truncated = false;
    let raw_name = element
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned);
    let name = raw_name.as_deref().map(|raw| {
        let (short, cut) = truncate_utf8_with_ellipsis(raw.trim(), MAX_LABEL_BYTES);
        truncated |= cut;
        short
    });

    let value = if content_suppressed {
        None
    } else {
        extract_visible_value(element).map(|raw| {
            let (short, cut) = truncate_utf8_with_ellipsis(&raw, MAX_VALUE_BYTES);
            truncated |= cut;
            short
        })
    };

    let description_key = if content_suppressed {
        None
    } else {
        element
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|raw| truncate_utf8_with_ellipsis(raw, MAX_LABEL_BYTES).0)
    };

    Some(ControlEntry {
        element_index,
        role,
        name,
        raw_name,
        value,
        state_flags,
        enabled,
        disabled,
        hidden,
        content_suppressed,
        supports_editable_text,
        has_click_action,
        has_bounds,
        backend_ref,
        description_key,
        truncated,
        content_key,
        parent_index: element
            .get("parent_index")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok()),
        actionable: semantic_actions.is_some_and(|actions| !actions.is_empty()),
    })
}

fn extract_visible_value(element: &Value) -> Option<String> {
    let direct = element.get("value").and_then(Value::as_str);
    if let Some(text) = direct
        && !text.is_empty()
    {
        return Some(text.to_string());
    }
    let text_content = element
        .get("text")
        .and_then(|text| text.get("content"))
        .and_then(Value::as_str);
    if let Some(content) = text_content
        && !content.is_empty()
    {
        return Some(content.to_string());
    }
    if let Some(numeric) = element.get("numeric_value") {
        if let Some(text) = numeric
            .get("text")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            return Some(text.to_string());
        }
        if let Some(current) = numeric.get("current").and_then(Value::as_f64) {
            return Some(format!("{current}"));
        }
    }
    if direct == Some("") || text_content == Some("") {
        return Some(String::new());
    }
    None
}

fn truncate_utf8_with_ellipsis(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    const ELLIPSIS: char = '…';
    let ellipsis_len = ELLIPSIS.len_utf8();
    if max_bytes <= ellipsis_len {
        return (ELLIPSIS.to_string(), true);
    }
    let cut = input.floor_char_boundary(max_bytes - ellipsis_len);
    let mut out = String::with_capacity(cut + ellipsis_len);
    out.push_str(&input[..cut]);
    out.push(ELLIPSIS);
    (out, true)
}
