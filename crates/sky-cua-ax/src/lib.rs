//! Accessibility (AX) runtime.
//!
//! Every AX call is synchronous IPC into the target application. Nothing in
//! this module's public surface blocks a tokio runtime thread: work runs on
//! dedicated worker lanes, one per target process, so an unresponsive
//! application stalls only its own lane. Each lane sets an AX messaging
//! timeout on the application element and honours the caller's deadline,
//! returning the partial tree read so far with `timed_out` set.
//!
//! This is the only crate that may touch an `AXUIElement`. It is empty on
//! other platforms.
#![cfg(target_os = "macos")]

mod actions;
mod background;
mod chromium;
pub mod compact;
mod detail;
mod element;
mod fence;
mod gesture;
mod identity;
mod lane;
mod menu;
mod observer;
mod ownership;
mod protected;
mod refs;
pub mod revision;
mod scroll;
mod shortcut;
mod target;
mod tree;
mod vocab;
mod window;

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod live_windows;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionOutcome, ActionRequest, ElementNode};
use sky_cua_platform::process::darwin::process_generation;

use sky_cua_macos_core::{
    compact_context, coords, input, keymap, permissions, types, window_match, windows,
};

use actions::Executed;
pub use actions::indexed::IndexedAction;
pub use background::background_unavailable;
use element::{AxElement, AxErr};
pub use fence::Reread;
use lane::{DEADLINE_GRACE, JobGuard, LaneContext, Lanes};
pub use ownership::Inventory;
use refs::RefStore;
pub use scroll::BackgroundScroll;
pub use target::{KeyboardProbe, KeyboardRecipient};
use tree::{Names, WalkOutput};
use types::MacWindow;

/// Protection status of an Accessibility text control.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ProtectionState {
    /// Confirmed unprotected.
    #[default]
    Unprotected,
    /// Confirmed protected (`AXSecureTextField` or `AXContainsProtectedContent == true`).
    Protected,
    /// Protection could not be established (e.g. `kAXErrorNoValue` when the attribute catalog
    /// lists `AXContainsProtectedContent` or cannot be read, malformed value, or unreadable subrole).
    Unknown,
}

impl ProtectionState {
    pub(crate) fn is_unprotected(self) -> bool {
        self == Self::Unprotected
    }
}

/// AppKit's protected-content flag also applies to ordinary text views.
pub(crate) fn protected_content_attribute() -> &'static str {
    static NAME: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        // SAFETY: AppKit exports this immutable attribute name for the process lifetime.
        unsafe { objc2_app_kit::NSAccessibilityContainsProtectedContentAttribute }.to_string()
    });
    &NAME
}

/// Classifies an `AXContainsProtectedContent` read before consulting the attribute catalog.
/// `kAXErrorNoValue` returns `Unknown`; callers may resolve it via `resolve_missing_protection`
/// when the element's attribute catalog was read cleanly, omits the protection attribute,
/// and the element is not `AXSecureTextField`.
pub(crate) fn protection_from_value(
    value: Result<&objc2_core_foundation::CFType, AxErr>,
) -> Result<ProtectionState, BackendError> {
    match value {
        Ok(v) => Ok(match v.downcast_ref::<objc2_core_foundation::CFBoolean>() {
            Some(flag) if flag.as_bool() => ProtectionState::Protected,
            Some(_) => ProtectionState::Unprotected,
            None => ProtectionState::Unknown,
        }),
        Err(AxErr::ATTRIBUTE_UNSUPPORTED) => Ok(ProtectionState::Unprotected),
        Err(AxErr::NO_VALUE) => Ok(ProtectionState::Unknown),
        Err(error) => Err(tree::ax_error(error, "protected content")),
    }
}

/// Resolves `kAXErrorNoValue` for `AXContainsProtectedContent` using the element's
/// attribute catalog (`AXUIElementCopyAttributeNames`) and secure-subrole check.
/// Only treats `NO_VALUE` as unprotected when the catalog was read cleanly,
/// contains `AXRole`, omits `AXContainsProtectedContent`, and the element is not
/// `AXSecureTextField`.
pub(crate) fn resolve_missing_protection(
    names: Result<&[String], AxErr>,
    secure_subrole: bool,
) -> Result<ProtectionState, BackendError> {
    if secure_subrole {
        return Ok(ProtectionState::Protected);
    }
    match names {
        Ok(catalog)
            if catalog.iter().any(|name| name == "AXRole")
                && !catalog
                    .iter()
                    .any(|name| name == protected_content_attribute()) =>
        {
            Ok(ProtectionState::Unprotected)
        }
        Ok(_) => Ok(ProtectionState::Unknown),
        Err(error @ (AxErr::CANNOT_COMPLETE | AxErr::INVALID_ELEMENT | AxErr::API_DISABLED)) => {
            Err(tree::ax_error(error, "protected content"))
        }
        Err(_) => Ok(ProtectionState::Unknown),
    }
}

/// Only an explicit false flag or an unsupported attribute permits access without a catalog check.
/// An existing attribute with no value does not establish that it is safe.
#[cfg(test)]
pub(crate) fn unprotected_content(
    value: Result<&objc2_core_foundation::CFType, AxErr>,
) -> Result<bool, BackendError> {
    Ok(protection_from_value(value)?.is_unprotected())
}

fn read_secure_subrole(element: &AxElement) -> Result<Option<bool>, BackendError> {
    match element.copy_attribute(&element::cf_string("AXSubrole")) {
        Ok(value) => Ok(element::as_string(&value).map(|role| vocab::is_secure(Some(&role)))),
        Err(error) if error.is_unsupported() => Ok(Some(false)),
        Err(error) => Err(tree::ax_error(error, "protected content")),
    }
}

/// The element's protection. A field once seen as a secure field stays protected.
pub(crate) fn element_protection(element: &AxElement) -> Result<ProtectionState, BackendError> {
    let live = live_protection(element)?;
    Ok(if protected::was_secure(element) {
        ProtectionState::Protected
    } else {
        live
    })
}

/// Reads an element's live protection status, consulting `AXUIElementCopyAttributeNames`
/// only when `AXContainsProtectedContent` returns `kAXErrorNoValue` on a non-secure element.
fn live_protection(element: &AxElement) -> Result<ProtectionState, BackendError> {
    match read_secure_subrole(element)? {
        Some(true) => return Ok(ProtectionState::Protected),
        Some(false) => {}
        None => return Ok(ProtectionState::Unknown),
    }
    let flag = element.copy_attribute(&element::cf_string(protected_content_attribute()));
    if matches!(flag, Err(AxErr::NO_VALUE)) {
        let names = element.attribute_names();
        let resolved = resolve_missing_protection(names.as_deref().map_err(|e| *e), false)?;
        if resolved.is_unprotected() {
            // Confirm subrole did not flip to AXSecureTextField during attribute_names IPC.
            match read_secure_subrole(element)? {
                Some(true) => return Ok(ProtectionState::Protected),
                Some(false) => {}
                None => return Ok(ProtectionState::Unknown),
            }
        }
        return Ok(resolved);
    }
    protection_from_value(flag.as_deref().map_err(|error| *error))
}

/// A single read distinguishes unsupported attributes from empty batch slots.
pub(crate) fn unprotected_element(element: &AxElement) -> Result<bool, BackendError> {
    Ok(element_protection(element)?.is_unprotected())
}

/// Limits for one tree read.
#[derive(Debug, Clone, Copy)]
pub struct TreeBudget {
    /// Wall-clock budget for the whole read.
    pub deadline: Duration,
    /// Hard cap on emitted elements.
    pub max_elements: usize,
    /// Hard cap on tree depth.
    pub max_depth: usize,
}

impl Default for TreeBudget {
    fn default() -> Self {
        Self {
            deadline: Duration::from_millis(2_500),
            max_elements: 1_500,
            max_depth: 64,
        }
    }
}

/// The result of reading one window's accessibility tree.
#[derive(Debug, Clone)]
pub struct AxTree {
    /// Flat pre-order element list. `element_index` equals the position in
    /// this vector, index 0 is the window, `parent_index` refers into it, and
    /// `backend_ref` is set on every element this runtime can act on later.
    /// Bounds are desktop points (`DesktopLogical`); the caller maps them
    /// into its capture, which it takes concurrently with this read.
    pub elements: Vec<ElementNode>,
    /// A traversal limit or an unverified attachment omitted part of the tree.
    pub truncated: bool,
    /// The deadline or an AX messaging timeout stopped the walk.
    pub timed_out: bool,
    /// What a Chromium window's page withheld from an otherwise full read.
    pub web_gap: Option<WebGap>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebGap {
    /// The window exposed its own controls but nothing of its page.
    Content,
    /// The page exposed buttons or links but no way to press any of them.
    Actions,
}

/// How long an action may wait for its lane: it can queue behind a tree read
/// of the same process (deadline plus grace) and then needs a few messages.
const ACTION_WAIT: Duration = Duration::from_secs(6);
/// Window lookup plus three writes.
const RAISE_WAIT: Duration = Duration::from_secs(6);
/// Window lookup plus a read or two.
const KEY_WINDOW_WAIT: Duration = Duration::from_secs(6);
/// Pause after activating a dormant Chromium tree before re-reading it;
/// Chromium builds the views tree within ~150 ms (the Linux backend measured
/// the same on AT-SPI).
const ACTIVATION_SETTLE: Duration = Duration::from_millis(200);
/// The role read and two attribute writes in `chromium::activate`.
const ACTIVATION_MESSAGES: u32 = 3;
/// Budget a post-activation re-read needs to be worth starting.
const MIN_REREAD: Duration = Duration::from_millis(250);

/// Handle to the AX worker lanes. Cheap to clone.
#[derive(Clone, Default)]
pub struct AxRuntime {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    lanes: Lanes,
    refs: Mutex<RefStore<AxElement>>,
    observations: Mutex<std::collections::VecDeque<target::Observation>>,
    menus: Mutex<std::collections::VecDeque<menu::ObservedMenu>>,
    generation: AtomicU64,
    /// Processes that accepted the Chromium activation write.
    activation_attempted: Mutex<chromium::ActivationAttempts>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.lanes.clear();
    }
}

impl std::fmt::Debug for AxRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let retained = self.inner.refs.lock().map(|refs| refs.len()).unwrap_or(0);
        f.debug_struct("AxRuntime")
            .field("lanes", &self.inner.lanes)
            .field("retained_reads", &retained)
            .finish()
    }
}

impl AxRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the accessibility tree of exactly `window`.
    ///
    /// `app_windows` is every CoreGraphics window of the same process in
    /// front-to-back order; it feeds `window_match::match_ax_window`. Fails
    /// closed with `AccessibilityCoverageLimited` when the AX window cannot be
    /// correlated exactly, and with the `permissions` missing-grant error when
    /// Accessibility is not granted.
    /// The original inventory limits attached controls to the surfaces
    /// chosen for capture. Only unscoped live probes omit it.
    pub async fn read_window_tree(
        &self,
        window: &MacWindow,
        app_windows: &[MacWindow],
        budget: TreeBudget,
        inventory: Option<&Inventory>,
    ) -> Result<AxTree, BackendError> {
        let started = Instant::now();
        let deadline = started + budget.deadline;
        let generation = self.inner.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let pid = window.pid;
        let owner = process_generation(pid as u32);
        let request = TreeRequest {
            window: window.clone(),
            app_windows: app_windows.to_vec(),
            attachments: inventory.map(|i| {
                i.scopes
                    .get(&window.window_id)
                    .into_iter()
                    .flat_map(ownership::Scope::attachments)
                    .map(|child| child.element.clone())
                    .collect()
            }),
            budget,
            deadline,
            output: tree::Output::Snapshot(generation),
        };
        let inner = Arc::clone(&self.inner);
        let mut output = self
            .inner
            .lanes
            .run(
                pid,
                budget.deadline + DEADLINE_GRACE,
                move |context, guard| read_on_lane(context, guard, &request, &inner),
            )
            .await?;
        if hosts_chromium_engine(window) {
            output.tree.web_gap = chromium::web_gap(&output);
        }
        tracing::debug!(
            pid,
            window_id = window.window_id,
            elements = output.tree.elements.len(),
            read = output.stats.read,
            round_trips = output.stats.round_trips,
            truncated = output.tree.truncated,
            timed_out = output.tree.timed_out,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "macOS Accessibility tree read"
        );
        let owner = owner
            .filter(|p| process_generation(p.pid) == Some(*p))
            .ok_or_else(|| target::stale("process changed during tree read"))?;
        if let Ok(mut refs) = self.inner.refs.lock() {
            refs.insert(owner, generation, output.handles, output.stamps);
        }
        Ok(output.tree)
    }

    /// Performs `request` as an AX semantic action when its
    /// `resolved_element.backend_ref` names a live element from an earlier
    /// tree read and AX supports the action. Returns `Ok(None)` when the
    /// request must fall through to physical input.
    pub async fn try_semantic_action(
        &self,
        request: &ActionRequest,
    ) -> Result<Option<ActionOutcome>, BackendError> {
        let Some(call) = actions::action_for_request(request)? else {
            return Ok(None);
        };
        let (element, stamp, owner) = self
            .inner
            .refs
            .lock()
            .ok()
            .and_then(|refs| refs.bound(&call.target))
            .ok_or_else(|| target::stale("element reference expired"))?;
        let observed = self
            .observation(request)?
            .ok_or_else(|| target::stale("missing window observation"))?;
        let mutating = Arc::new(AtomicBool::new(false));
        let lane_mutating = Arc::clone(&mutating);
        let action = call.action.clone();
        let result = self
            .inner
            .lanes
            .run(call.target.pid, ACTION_WAIT, move |context, guard| {
                observed.validate(context, guard, Some(&element), None)?;
                stamp.verify(&element)?;
                if process_generation(owner.pid) != Some(owner) {
                    return Err(target::stale("process incarnation changed"));
                }
                actions::execute(&element, &action, &lane_mutating, guard)
            })
            .await;
        match result {
            Ok(Executed::Done(message)) => Ok(Some(actions::success(message))),
            Ok(Executed::Unsupported) if call.action.requires_ax_success() => {
                Err(BackendError::new(
                    BackendErrorCode::ActionRequiresPhysicalInput,
                    format!(
                        "macOS Accessibility {} was unavailable for the selected element",
                        call.action.primitive_name()
                    ),
                ))
            }
            Ok(Executed::Unsupported) => Ok(None),
            Err(error)
                if error.code == BackendErrorCode::DesktopRequestDeadlineExceeded.as_str()
                    && mutating.load(Ordering::SeqCst) =>
            {
                Err(BackendError::new(
                    BackendErrorCode::CuaActionOutcomeUnknown,
                    format!(
                        "macOS Accessibility {} was sent but its lane did not answer: {}",
                        call.action.primitive_name(),
                        error.message
                    ),
                ))
            }
            Err(error) if call.action.must_surface_error(&error) => Err(error),
            Err(error) => {
                tracing::debug!(
                    code = error.code,
                    message = %error.message,
                    "macOS Accessibility semantic action failed; falling back to physical input"
                );
                Ok(None)
            }
        }
    }

    /// Raises `window` within its application (`AXRaise`) and makes it main.
    pub async fn raise_window(
        &self,
        window: &MacWindow,
        app_windows: &[MacWindow],
    ) -> Result<(), BackendError> {
        let window = window.clone();
        let app_windows = app_windows.to_vec();
        self.inner
            .lanes
            .run(window.pid, RAISE_WAIT, move |context, guard| {
                window::raise(context, guard, &Names::new(), &window, &app_windows)
            })
            .await
    }

    /// Whether `window` is the window its application hands key events to,
    /// so keyboard input posted to the process lands in it.
    pub async fn window_receives_keys(
        &self,
        window: &MacWindow,
        app_windows: &[MacWindow],
    ) -> Result<bool, BackendError> {
        let window = window.clone();
        let app_windows = app_windows.to_vec();
        self.inner
            .lanes
            .run(window.pid, KEY_WINDOW_WAIT, move |context, guard| {
                window::receives_keys(context, guard, &Names::new(), &window, &app_windows)
            })
            .await
    }

    /// Whether a physical pointer event at `point` would hit exactly `window`,
    /// or a context menu of it that `snapshot` shows.
    pub async fn window_receives_pointer(
        &self,
        window: &MacWindow,
        inventory: &Inventory,
        snapshot: Option<&str>,
        point: (f64, f64),
    ) -> Result<bool, BackendError> {
        let Some(scope) = inventory.scopes.get(&window.window_id) else {
            return Ok(false);
        };
        let scope = scope.clone();
        let bounds = window.bounds.clone();
        let read = self
            .observed_window(snapshot, window.window_id)
            .map(|observed| (observed.window.pid, observed.before_read));
        let inner = Arc::clone(&self.inner);
        self.inner
            .lanes
            .run(window.pid, KEY_WINDOW_WAIT, move |_, guard| {
                window::receives_pointer(guard, &scope, &bounds, point, |element| {
                    read.is_ok_and(|(pid, before)| {
                        inner
                            .refs
                            .lock()
                            .is_ok_and(|refs| refs.first_after(pid, before).contains(element))
                    })
                })
            })
            .await
    }

    /// Why a left click at `point` cannot be delivered to `window` in the
    /// background; see `window::background_click_refusal`.
    pub async fn background_click_refusal(
        &self,
        window: &MacWindow,
        app_windows: &[MacWindow],
        point: Option<(f64, f64)>,
    ) -> Result<Option<&'static str>, BackendError> {
        let window = window.clone();
        let app_windows = app_windows.to_vec();
        self.inner
            .lanes
            .run(window.pid, KEY_WINDOW_WAIT, move |context, guard| {
                window::background_click_refusal(
                    context,
                    guard,
                    &Names::new(),
                    &window,
                    &app_windows,
                    point,
                )
            })
            .await
    }

    /// Waits for any still-returning native `AXPress` calls for `pid` to
    /// finish before releasing the desktop lane after an early sequence stop.
    pub async fn drain_sequence(&self, pid: i32) -> Result<(), BackendError> {
        self.inner.lanes.drain_pending_presses(pid).await
    }

    /// Drops retained element handles and worker lanes after a request was
    /// abandoned for exceeding its deadline.
    pub async fn reset(&self) {
        if let Ok(mut refs) = self.inner.refs.lock() {
            refs.clear();
        }
        if let Ok(mut observations) = self.inner.observations.lock() {
            observations.clear();
        }
        if let Ok(mut menus) = self.inner.menus.lock() {
            menus.clear();
        }
        self.inner.lanes.clear();
    }
}

/// Errors a non-primitive action reports instead of falling back: a stale
/// snapshot, an action that may already have happened, or a missing grant.
fn must_surface(error: &BackendError) -> bool {
    [
        BackendErrorCode::SnapshotStale,
        BackendErrorCode::ActionRequiresPhysicalInput,
        BackendErrorCode::CuaActionOutcomeUnknown,
        BackendErrorCode::PermissionRequired,
        BackendErrorCode::InvalidRequest,
    ]
    .iter()
    .any(|code| error.code == code.as_str())
}

/// Whether `window` belongs to an application that ships a Chromium engine
/// (Chromium browsers and Electron applications).
#[must_use]
pub fn hosts_chromium_engine(window: &MacWindow) -> bool {
    window
        .executable
        .as_deref()
        .is_some_and(|executable| chromium::engine(executable).is_some())
}

/// True when `backend_ref` was issued by this runtime.
#[must_use]
pub fn is_ax_backend_ref(backend_ref: &str) -> bool {
    refs::is_ax_ref(backend_ref)
}

struct TreeRequest {
    window: MacWindow,
    app_windows: Vec<MacWindow>,
    attachments: Option<Vec<AxElement>>,
    budget: TreeBudget,
    deadline: Instant,
    output: tree::Output,
}

/// Records one walk of a Chromium window, so a cold start can be judged from
/// each read rather than only from the tree finally returned.
fn trace_phase(pid: i32, phase: &str, walk: &WalkOutput, started: Instant) {
    tracing::debug!(
        pid,
        phase,
        elements = walk.tree.elements.len(),
        web_areas = walk.stats.web_areas,
        empty_web_areas = walk.stats.empty_web_areas,
        web_elements = walk.stats.web_elements,
        web_controls = walk.stats.web_controls,
        web_pressable = walk.stats.web_pressable,
        truncated = walk.tree.truncated,
        timed_out = walk.tree.timed_out,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "Chromium accessibility phase"
    );
}

fn read_on_lane(
    context: &LaneContext,
    guard: &JobGuard<'_>,
    request: &TreeRequest,
    inner: &Inner,
) -> Result<WalkOutput, BackendError> {
    tracing::debug!(
        pid = context.pid,
        window_id = request.window.window_id,
        worker = std::thread::current().name(),
        "reading macOS Accessibility window on lane"
    );
    let names = Names::for_window(&request.window);
    let root = window::find_window(
        context,
        guard,
        &names,
        &request.window,
        &request.app_windows,
    )?;
    walk_root(context, guard, request, inner, &names, &root)
}

fn walk_root(
    context: &LaneContext,
    guard: &JobGuard<'_>,
    request: &TreeRequest,
    inner: &Inner,
    names: &Names,
    root: &AxElement,
) -> Result<WalkOutput, BackendError> {
    let walk = |deadline: Instant| {
        tree::walk(
            names,
            root,
            context.pid,
            request.output,
            deadline,
            request.budget,
            request.attachments.as_deref(),
        )
    };
    let started = Instant::now();
    let first = walk(request.deadline)?;
    let Some(engine) = request
        .window
        .executable
        .as_deref()
        .and_then(chromium::engine)
    else {
        return Ok(first);
    };
    trace_phase(context.pid, "initial", &first, started);
    if !chromium::should_activate(&first) {
        return Ok(first);
    }
    let Some(process) = u32::try_from(context.pid)
        .ok()
        .and_then(sky_cua_platform::process::darwin::process_generation)
    else {
        return Ok(first);
    };
    if guard.is_abandoned() {
        // Waking the tree writes to the application; an expired read must not.
        return Ok(first);
    }
    if Instant::now() + ACTIVATION_MESSAGES * lane::MESSAGING_TIMEOUT
        > request.deadline + DEADLINE_GRACE
    {
        // Each activation message can wait out the messaging timeout. Without
        // room for all three inside the caller's wait the lane would be abandoned
        // and this tree lost; the next read wakes the application instead.
        return Ok(first);
    }
    let first_attempt = inner
        .activation_attempted
        .lock()
        .is_ok_and(|mut attempted| attempted.claim(process));
    if !first_attempt {
        return Ok(first);
    }
    let started = Instant::now();
    let accepted = chromium::activate(&context.app, guard);
    tracing::debug!(
        pid = context.pid,
        phase = "activation",
        ?accepted,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "Chromium accessibility phase"
    );
    if let Ok(mut attempted) = inner.activation_attempted.lock() {
        attempted.settle(&process, &accepted);
    }
    if Instant::now() + ACTIVATION_SETTLE + MIN_REREAD > request.deadline {
        // No budget left to re-read; the next read sees the woken tree.
        return Ok(first);
    }
    std::thread::sleep(ACTIVATION_SETTLE);
    let started = Instant::now();
    let Ok(second) = walk(request.deadline) else {
        return Ok(first);
    };
    trace_phase(context.pid, "reread", &second, started);
    tracing::debug!(
        pid = context.pid,
        ?engine,
        ?accepted,
        before = first.stats.read,
        web_areas = first.stats.web_areas,
        empty_web_areas = first.stats.empty_web_areas,
        web_areas_after = second.stats.web_areas,
        web_elements = first.stats.web_elements,
        web_elements_after = second.stats.web_elements,
        after = second.stats.read,
        "re-read Chromium accessibility tree after activation request"
    );
    Ok(if chromium::prefer_reread(&first, &second) {
        second
    } else {
        first
    })
}
