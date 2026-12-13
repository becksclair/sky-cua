//! Session presence on macOS through IOKit power assertions.
//!
//! `inhibit_lock` maps to `PreventUserIdleDisplaySleep` and `inhibit_suspend`
//! to `PreventUserIdleSystemSleep`. Each is an independent slot: a failure in
//! one never drops the other, and a later ensure retries only what is missing.
//! The display assertion stops idle display sleep; it does not stop a manual
//! lock, a lock policy, lid close or user switching. macOS offers sky-cua no
//! unlock, relock or lock-state primitive, and this module never changes
//! power settings or simulates activity.
//!
//! The manager is pure over `PowerAssertionProvider` so lifecycle and failure
//! paths are tested with a fake provider on every target; the IOKit provider
//! is macOS-only. powerd drops a process's assertions when it exits.

#[cfg(target_os = "macos")]
mod native;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sky_cua_platform::model::{
    DoctorCheck, DoctorReport, DoctorSessionPresenceReport, SessionPresenceIntent,
    SessionPresenceStatus,
};

pub const BACKEND_NAME: &str = "macos-power-assertion";
const ASSERTION_NAME: &str = "sky-cua desktop task active";
const UNLOCK_UNSUPPORTED: &str = "macOS provides no supported API to unlock the session";
const RELOCK_UNSUPPORTED: &str = "sky-cua does not lock macOS sessions";
const LOCK_STATE_UNSUPPORTED: &str = "sky-cua does not read the macOS screen lock state";

/// The assertion type behind one presence flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssertionKind {
    DisplayIdle,
    SystemIdle,
}

impl AssertionKind {
    /// The IOKit assertion type string, as `pmset -g assertions` lists it.
    #[must_use]
    pub fn type_name(self) -> &'static str {
        match self {
            Self::DisplayIdle => "PreventUserIdleDisplaySleep",
            Self::SystemIdle => "PreventUserIdleSystemSleep",
        }
    }

    fn guarantee(self) -> &'static str {
        match self {
            Self::DisplayIdle => {
                "prevents idle display sleep only; a manual lock, lock policy, lid close or user \
                 switch still locks the session"
            }
            Self::SystemIdle => {
                "prevents idle system sleep only; lid close, low battery and explicit sleep still \
                 sleep the Mac"
            }
        }
    }
}

/// Creates and releases assertions. Errors are human-readable details.
pub trait PowerAssertionProvider: Send + Sync {
    fn create(&self, kind: AssertionKind, name: &str) -> Result<u32, String>;
    fn release(&self, id: u32) -> Result<(), String>;
}

pub struct PowerAssertionManager {
    state: Mutex<PowerAssertionState>,
    provider: Arc<dyn PowerAssertionProvider>,
}

#[derive(Debug, Default)]
struct PowerAssertionState {
    display: AssertionSlot,
    system: AssertionSlot,
}

/// One assertion: its id while held and the last create or release error.
#[derive(Debug, Default)]
struct AssertionSlot {
    held: Option<u32>,
    last_error: Option<String>,
}

impl PowerAssertionManager {
    #[must_use]
    pub fn with_provider(provider: Arc<dyn PowerAssertionProvider>) -> Self {
        Self {
            state: Mutex::new(PowerAssertionState::default()),
            provider,
        }
    }

    /// Creates each requested assertion that is not held yet. Additive: an
    /// assertion held from an earlier ensure stays until release.
    pub fn ensure(&self, intent: SessionPresenceIntent) -> SessionPresenceStatus {
        let mut state = self.lock();
        let mut details = Vec::new();
        if intent.unlock {
            details.push(format!(
                "unlock requested but skipped: {UNLOCK_UNSUPPORTED}"
            ));
        }
        for (requested, kind) in [
            (intent.inhibit_lock, AssertionKind::DisplayIdle),
            (intent.inhibit_suspend, AssertionKind::SystemIdle),
        ] {
            if requested {
                details.push(self.acquire(state.slot(kind), kind));
            }
        }
        status_from(&state, details)
    }

    /// Releases every held assertion. A failed release keeps its id so the
    /// status stays honest and a later release retries it.
    pub fn release(&self, relock: bool) -> SessionPresenceStatus {
        let mut state = self.lock();
        let mut details = Vec::new();
        for kind in [AssertionKind::DisplayIdle, AssertionKind::SystemIdle] {
            if let Some(detail) = self.release_slot(state.slot(kind), kind) {
                details.push(detail);
            }
        }
        if details.is_empty() {
            details.push("no power assertion was held".to_string());
        }
        if relock {
            details.push(format!(
                "relock requested but skipped: {RELOCK_UNSUPPORTED}"
            ));
        }
        status_from(&state, details)
    }

    /// Reads held state without touching IOKit.
    pub fn status(&self) -> SessionPresenceStatus {
        status_from(&self.lock(), Vec::new())
    }

    /// Read-only doctor report: assertions need no privacy grant, so support
    /// is reported unless the last attempt on that slot failed.
    pub fn doctor_report(&self) -> DoctorSessionPresenceReport {
        let state = self.lock();
        DoctorSessionPresenceReport {
            backend: BACKEND_NAME.to_string(),
            unlock: DoctorCheck {
                name: "unlock".to_string(),
                ok: false,
                detail: UNLOCK_UNSUPPORTED.to_string(),
            },
            inhibit_lock: slot_check("inhibit_lock", &state.display, AssertionKind::DisplayIdle),
            inhibit_suspend: slot_check(
                "inhibit_suspend",
                &state.system,
                AssertionKind::SystemIdle,
            ),
            lock_state_readable: DoctorCheck {
                name: "lock_state_readable".to_string(),
                ok: false,
                detail: LOCK_STATE_UNSUPPORTED.to_string(),
            },
        }
    }

    /// Replaces the doctor's presence section and readiness with this
    /// manager's report.
    pub fn apply_to_doctor(&self, report: &mut DoctorReport) {
        let presence = self.doctor_report();
        report.readiness.can_inhibit_presence =
            presence.inhibit_lock.ok || presence.inhibit_suspend.ok;
        report.readiness.can_unlock_session = false;
        report.session_presence = Some(presence);
    }

    fn acquire(&self, slot: &mut AssertionSlot, kind: AssertionKind) -> String {
        if let Some(id) = slot.held {
            return format!("{} already held (id {id})", kind.type_name());
        }
        match self.provider.create(kind, ASSERTION_NAME) {
            Ok(id) => {
                slot.held = Some(id);
                slot.last_error = None;
                format!("created {} (id {id})", kind.type_name())
            }
            Err(error) => {
                let detail = format!("{} failed: {error}", kind.type_name());
                slot.last_error = Some(detail.clone());
                detail
            }
        }
    }

    fn release_slot(&self, slot: &mut AssertionSlot, kind: AssertionKind) -> Option<String> {
        let id = slot.held?;
        Some(match self.provider.release(id) {
            Ok(()) => {
                slot.held = None;
                slot.last_error = None;
                format!("released {} (id {id})", kind.type_name())
            }
            Err(error) => {
                let detail = format!("releasing {} (id {id}) failed: {error}", kind.type_name());
                slot.last_error = Some(detail.clone());
                detail
            }
        })
    }

    fn lock(&self) -> MutexGuard<'_, PowerAssertionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(target_os = "macos")]
impl Default for PowerAssertionManager {
    fn default() -> Self {
        Self::with_provider(Arc::new(native::IoKitPowerAssertions))
    }
}

impl Drop for PowerAssertionManager {
    fn drop(&mut self) {
        let mut state = self.lock();
        for kind in [AssertionKind::DisplayIdle, AssertionKind::SystemIdle] {
            if let Some(id) = state.slot(kind).held.take() {
                let _ = self.provider.release(id);
            }
        }
    }
}

impl std::fmt::Debug for PowerAssertionManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PowerAssertionManager")
            .field("state", &*self.lock())
            .finish_non_exhaustive()
    }
}

impl PowerAssertionState {
    fn slot(&mut self, kind: AssertionKind) -> &mut AssertionSlot {
        match kind {
            AssertionKind::DisplayIdle => &mut self.display,
            AssertionKind::SystemIdle => &mut self.system,
        }
    }
}

fn status_from(state: &PowerAssertionState, mut details: Vec<String>) -> SessionPresenceStatus {
    if details.is_empty() {
        for (slot, kind) in [
            (&state.display, AssertionKind::DisplayIdle),
            (&state.system, AssertionKind::SystemIdle),
        ] {
            details.push(match (slot.held, &slot.last_error) {
                (Some(id), _) => format!("{} held (id {id})", kind.type_name()),
                (None, Some(error)) => error.clone(),
                (None, None) => format!("{} not held", kind.type_name()),
            });
        }
    }
    SessionPresenceStatus {
        backend: BACKEND_NAME.to_string(),
        supported: true,
        unlock_supported: false,
        locked: None,
        lock_inhibited: state.display.held.is_some(),
        suspend_inhibited: state.system.held.is_some(),
        detail: details.join("; "),
    }
}

fn slot_check(name: &str, slot: &AssertionSlot, kind: AssertionKind) -> DoctorCheck {
    let held = match slot.held {
        Some(id) => format!("held (id {id})"),
        None => "not held".to_string(),
    };
    let mut detail = format!("{} {held}; {}", kind.type_name(), kind.guarantee());
    if let Some(error) = &slot.last_error {
        detail.push_str("; last error: ");
        detail.push_str(error);
    }
    DoctorCheck {
        name: name.to_string(),
        ok: slot.last_error.is_none(),
        detail,
    }
}

#[cfg(test)]
mod tests;
