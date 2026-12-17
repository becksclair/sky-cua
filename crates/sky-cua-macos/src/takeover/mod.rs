//! Local authority for an explicitly shared interactive Mac session.
//! One-shot and background actions never construct this controller.
//! Capture an Epoch *before* queuing work or asking a planner. Reuse that
//! exact handle at each commit, including after any wait or target check.
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

use sky_cua_platform::local_control::{Interruption, LocalControl, OnInterrupt};
use sky_cua_platform::model::CuaCancellation;

#[cfg(all(test, target_os = "macos"))]
mod guest;
#[cfg(target_os = "macos")]
mod native;
#[cfg(test)]
mod tests;

const MAX_HELD: usize = 8;
const MONITOR_TIMEOUT: Duration = Duration::from_millis(500);
const MONITOR_START: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    HostPause,
    Activity,
    Escape,
    HostStop,
    Disconnected,
    MonitorLost,
    SessionInactive,
    CleanupFailed,
}

impl Reason {
    /// What the owner has to hear. It already knows what it did itself.
    fn interruption(self) -> Option<Interruption> {
        match self {
            Self::Activity => Some(Interruption::Activity),
            Self::Escape => Some(Interruption::Escape),
            Self::MonitorLost | Self::SessionInactive | Self::CleanupFailed => {
                Some(Interruption::Lost)
            }
            Self::HostPause | Self::HostStop | Self::Disconnected => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Armed,
    Paused(Reason),
    Stopped(Reason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    MonitoringUnavailable,
    InputBusy,
    Interrupted,
    ObservationRequired,
    InvalidEvent,
}

impl Refusal {
    /// What an owner hears when arming fails.
    fn interruption(self) -> Interruption {
        match self {
            Self::InputBusy => Interruption::Activity,
            _ => Interruption::Lost,
        }
    }
}

/// The transport owns this object. Dropping it revokes even outstanding
/// clones of the executor's epoch and the independent local stop handle.
pub struct Session {
    control: Control,
}

#[derive(Clone)]
pub struct Control(Arc<Shared>);

/// Shared observers can listen but cannot cancel another consumer's session.
#[derive(Clone)]
pub struct Signal(CuaCancellation);

impl Signal {
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    pub async fn cancelled(&self) {
        self.0.cancelled().await
    }
}

#[derive(Clone)]
pub struct Epoch {
    control: Control,
    number: u64,
    signal: CuaCancellation,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    interrupted: OnceLock<OnInterrupt>,
    #[cfg(target_os = "macos")]
    echoes: Mutex<native::Echoes>,
}

struct State {
    phase: Phase,
    epoch: u64,
    revision: u64,
    signal: CuaCancellation,
    heartbeat: Option<Instant>,
    writing: bool,
    pressing: bool,
    held: Vec<Release>,
    releasing: Option<u64>,
    next_id: u64,
    #[cfg(test)]
    timing: Option<(Instant, Instant)>,
}

struct Release {
    id: u64,
    requested: bool,
    post: Box<dyn FnOnce() + Send>,
}

/// Drop at the normal up boundary. Cancellation can claim the very same
/// callback first, even if the task still holds this object.
#[must_use]
pub struct Held {
    control: Control,
    id: u64,
}

impl Session {
    fn start() -> Result<Self, Refusal> {
        let control = Control(Arc::new(Shared {
            state: Mutex::new(State {
                phase: Phase::Armed,
                epoch: 1,
                revision: 0,
                signal: CuaCancellation::new(),
                heartbeat: None,
                writing: false,
                pressing: false,
                held: Vec::with_capacity(MAX_HELD),
                releasing: None,
                next_id: 0,
                #[cfg(test)]
                timing: None,
            }),
            changed: Condvar::new(),
            interrupted: OnceLock::new(),
            #[cfg(target_os = "macos")]
            echoes: Mutex::default(),
        }));
        let worker = control.clone();
        std::thread::Builder::new()
            .name("sky-input-release".into())
            .spawn(move || worker.cleanup())
            .map_err(|_| Refusal::MonitoringUnavailable)?;
        Ok(Self { control })
    }

    /// Runs `watch` on its own thread and waits until it reports ready.
    fn watched_by(
        interrupted: OnInterrupt,
        watch: impl FnOnce(&Control, mpsc::SyncSender<()>) -> Reason + Send + 'static,
    ) -> Result<Self, Interruption> {
        let session = Self::start().map_err(Refusal::interruption)?;
        let control = session.control();
        let (ready, result) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("sky-local-stop".into())
            .spawn(move || {
                let reason = watch(&control, ready);
                control.interrupt(reason);
            })
            .map_err(|_| Interruption::Lost)?;
        let ready = result.recv_timeout(MONITOR_START).is_ok();
        // One lock decides who reports an interruption: an earlier one is the
        // error here, and the owner hears a later one. Never both.
        let armed = {
            let state = session.control.lock();
            match state.phase {
                Phase::Armed if ready && !state.expired(Instant::now()) => {
                    let _ = session.control.0.interrupted.set(interrupted);
                    Ok(())
                }
                Phase::Armed => Err(Interruption::Lost),
                Phase::Paused(reason) | Phase::Stopped(reason) => {
                    Err(reason.interruption().unwrap_or(Interruption::Lost))
                }
            }
        };
        armed.map(|()| session)
    }

    pub fn control(&self) -> Control {
        self.control.clone()
    }

    pub fn epoch(&self) -> Result<Epoch, Refusal> {
        let state = self.control.lock();
        if state.phase != Phase::Armed || state.expired(Instant::now()) {
            return Err(Refusal::Interrupted);
        }
        Ok(Epoch {
            control: self.control(),
            number: state.epoch,
            signal: state.signal.clone(),
        })
    }

    /// Call only on a local user's explicit resume request. The closure must
    /// obtain and validate a new actionable observation, never a cached preview.
    /// Any intervening activity invalidates that observation.
    pub fn resume_after_user_request<T>(
        &self,
        observe: impl FnOnce() -> Option<T>,
    ) -> Result<(Epoch, T), Refusal> {
        let revision = {
            let state = self.control.lock();
            if !matches!(state.phase, Phase::Paused(_)) || !state.idle() {
                return Err(Refusal::Interrupted);
            }
            state.revision
        };
        let observation = observe().ok_or(Refusal::ObservationRequired)?;
        Ok((self.finish_resume(revision)?, observation))
    }

    /// `revision` comes from before the observation began.
    fn finish_resume(&self, revision: u64) -> Result<Epoch, Refusal> {
        #[cfg(target_os = "macos")]
        native::check_resume(&self.control)?;
        let mut state = self.control.lock();
        if state.revision != revision || !matches!(state.phase, Phase::Paused(_)) || !state.idle() {
            return Err(Refusal::Interrupted);
        }
        state.epoch += 1;
        state.revision += 1;
        state.phase = Phase::Armed;
        state.signal = CuaCancellation::new();
        drop(state);
        self.epoch()
    }
}

/// For an owner whose observations are asynchronous.
impl LocalControl for Session {
    fn mark(&self) -> u64 {
        self.control.lock().revision
    }

    fn ready(&self, mark: u64) -> bool {
        if matches!(self.control.phase(), Phase::Paused(_)) {
            return self.finish_resume(mark).is_ok();
        }
        let state = self.control.lock();
        state.phase == Phase::Armed && state.revision == mark && !state.expired(Instant::now())
    }

    fn input_idle(&self) -> bool {
        #[cfg(target_os = "macos")]
        if native::idle_input().is_err() {
            return false;
        }
        self.control.lock().idle()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.control.interrupt(Reason::Disconnected);
    }
}

impl State {
    fn idle(&self) -> bool {
        !self.writing && self.held.is_empty() && self.releasing.is_none()
    }

    fn expired(&self, now: Instant) -> bool {
        self.heartbeat
            .is_some_and(|last| now.duration_since(last) >= MONITOR_TIMEOUT)
    }
}

impl Control {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap()
    }

    pub fn phase(&self) -> Phase {
        self.lock().phase
    }

    pub fn pause(&self) {
        self.interrupt(Reason::HostPause);
    }

    pub fn stop(&self) {
        self.interrupt(Reason::HostStop);
    }

    fn interrupt(&self, reason: Reason) {
        #[cfg(test)]
        let detected = Instant::now();
        let mut state = self.lock();
        if matches!(state.phase, Phase::Stopped(_)) {
            return;
        }
        state.revision += 1;
        state.phase = match reason {
            Reason::Activity | Reason::HostPause => Phase::Paused(reason),
            _ => Phase::Stopped(reason),
        };
        let signal = state.signal.clone();
        #[cfg(test)]
        state.timing.get_or_insert((detected, Instant::now()));
        drop(state);
        // No writer, overlay or transport lock on this path. Wake cleanup
        // before waking admission, the owner and any host waiter.
        self.0.changed.notify_all();
        signal.cancel();
        if let (Some(tell), Some(why)) = (self.0.interrupted.get(), reason.interruption()) {
            tell(why);
        }
    }

    fn cleanup(&self) {
        let mut state = self.lock();
        loop {
            let stopped = matches!(state.phase, Phase::Stopped(_));
            if stopped && !state.pressing && state.held.is_empty() {
                return;
            }
            let now = Instant::now();
            if !stopped && state.expired(now) {
                let age_ms = state
                    .heartbeat
                    .map(|last| now.duration_since(last).as_millis() as u64);
                tracing::warn!(
                    heartbeat_age_ms = ?age_ms,
                    timeout_ms = MONITOR_TIMEOUT.as_millis() as u64,
                    "takeover cleanup watchdog detected expired monitor heartbeat"
                );
                drop(state);
                self.interrupt(Reason::MonitorLost);
                state = self.lock();
                continue;
            }
            if !state.pressing
                && state
                    .held
                    .last()
                    .is_some_and(|r| r.requested || state.phase != Phase::Armed)
            {
                let release = state.held.pop().unwrap();
                state.releasing = Some(release.id);
                drop(state);
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(release.post)).is_err() {
                    self.interrupt(Reason::CleanupFailed);
                }
                state = self.lock();
                state.releasing = None;
                self.0.changed.notify_all();
                continue;
            }
            state = self
                .0
                .changed
                .wait_timeout(state, MONITOR_TIMEOUT / 2)
                .unwrap()
                .0;
        }
    }

    /// Local drain acknowledgement, independent of host delivery. A timeout
    /// means an in-flight write or release still has an unknown outcome.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let (state, _) = self
            .0
            .changed
            .wait_timeout_while(self.lock(), timeout, |s| !s.idle())
            .unwrap();
        state.idle()
    }
}

impl Epoch {
    pub fn number(&self) -> u64 {
        self.number
    }

    /// Use for admission and host notification. Interrupt via Control so
    /// cleanup and the reason are committed before notifying waiters.
    pub fn cancellation(&self) -> Signal {
        Signal(self.signal.clone())
    }

    /// The reservation is the commit boundary for one already prepared
    /// primitive. Never put planning, validation, sleeps or multiple posts here.
    pub fn dispatch<T>(&self, post: impl FnOnce() -> T) -> Result<T, Refusal> {
        let _commit = self.reserve(None)?;
        Ok(post())
    }

    fn check_authority(&self, state: &State) -> Result<(), Refusal> {
        if state.phase != Phase::Armed
            || state.epoch != self.number
            || state.expired(Instant::now())
        {
            return Err(Refusal::Interrupted);
        }
        Ok(())
    }

    fn reserve(&self, release: Option<Box<dyn FnOnce() + Send>>) -> Result<Commit, Refusal> {
        let mut state = self.control.lock();
        self.check_authority(&state)?;
        if state.writing
            || state.releasing.is_some()
            || state.held.iter().any(|r| r.requested)
            || (release.is_some() && state.held.len() == MAX_HELD)
        {
            return Err(Refusal::InputBusy);
        }
        state.writing = true;
        state.pressing = release.is_some();
        if let Some(post) = release {
            state.next_id += 1;
            let id = state.next_id;
            state.held.push(Release {
                id,
                requested: false,
                post,
            });
        }
        Ok(Commit(self.control.clone()))
    }

    /// A down has exactly one preallocated, infallible matching up. Keep
    /// this private so unvalidated pairs cannot enter the native adapter.
    fn press(
        &self,
        down: impl FnOnce(),
        up: impl FnOnce() + Send + 'static,
    ) -> Result<Held, Refusal> {
        let _commit = self.reserve(Some(Box::new(up)))?;
        let held = Held {
            control: self.control.clone(),
            id: self.control.lock().next_id,
        };
        down();
        Ok(held)
    }
}

struct Commit(Control);

impl Drop for Commit {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.writing = false;
        state.pressing = false;
        drop(state);
        let Control(shared) = &self.0;
        shared.changed.notify_all();
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut state = self.control.lock();
        if let Some(release) = state.held.iter_mut().find(|r| r.id == self.id) {
            release.requested = true;
            self.control.0.changed.notify_all();
        }
    }
}

impl Held {
    /// Finish a normally completed pair before the next dispatch. Release
    /// nested pairs in reverse order. A timeout never retries an up.
    pub fn release(self, timeout: Duration) -> bool {
        let control = self.control.clone();
        let id = self.id;
        drop(self);
        let (state, _) = control
            .0
            .changed
            .wait_timeout_while(control.lock(), timeout, |s| {
                s.releasing == Some(id) || s.held.iter().any(|r| r.id == id)
            })
            .unwrap();
        state.releasing != Some(id) && !state.held.iter().any(|r| r.id == id)
    }
}
