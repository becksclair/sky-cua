//! The whole session against a fake desktop that logs every press beside the
//! interruptions already in force.
use super::*;
use crate::daemon::operator::contract::{
    Basis, Body, CancelReason, Cause, CloseReason, Command, Kind, Message, PauseReason, Refusal,
};
use crate::daemon::operator::machine::{IDLE, JOURNAL, Scope};
use crate::daemon::operator::tests::{OWNER, Rng, window};
use crate::daemon::operator::{Consent, Control, Planner, Subscriber};
use crate::ipc_server::{ConnectionTracker, IDLE_TIMEOUT, daemon_idle_timed_out};
use crate::snapshot_manager::DRAG_CALLER;
use futures_util::FutureExt as _;
use sky_cua_platform::backend::ActionTargeting;
use sky_cua_platform::early_read::{self, EarlyTree};
use sky_cua_platform::local_control::{Interruption, LocalControl, OnInterrupt};
use sky_cua_platform::model::{
    AppShotEnvelope, CUA_SERVICE_MAX_DEADLINE_MS, DiagnosticEntry, MacEffect, MacEffectOutcome,
    MacEffectReceipt, MacSequenceDispatch, ObservationCause, ObservationClose,
    ObservationConfidence, ObservationEvidence as Evidence,
};
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;

#[cfg(target_os = "macos")]
mod live;

const LIMIT: Duration = Duration::from_secs(10);
const TTL: Duration = Duration::from_secs(60);
const KEYS: [&str; 4] = ["North", "South", "East", "West"];

/// `through` is the newest command sent when the interruption took effect.
#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Press {
        command: u64,
        step: usize,
    },
    /// No earlier command may press again.
    Stopped {
        through: u64,
    },
    /// Only the step in flight may still press.
    Revised {
        through: u64,
    },
}

/// Holds native work at a chosen point.
#[derive(Clone, Default)]
pub(super) struct Gate {
    reached: Arc<Notify>,
    release: Arc<Notify>,
}

impl Gate {
    pub(super) async fn pass(&self) {
        self.reached.notify_one();
        self.release.notified().await;
    }
}

/// What the desktop notices about the window after its Accessibility read.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// Accessibility changed. Lasts until the test clears it.
    Controls,
    /// The window repainted. Lasts until the test clears it.
    Repaint,
    Moved,
    /// The window moved during the read and was back at its end.
    MovedBack,
    Sheet,
    /// Everything that only lacks proof.
    LostConfidence,
    Unreadable,
    Crash,
}

/// A read that supports no input, for the session or for anyone else.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Weak {
    ReadOnly,
    Truncated,
}

/// A stand-in for the person at the Mac and the monitor that notices them.
#[derive(Default)]
struct Person {
    monitor: Mutex<Option<OnInterrupt>>,
    refuses: Mutex<Option<Interruption>>,
    holds_input: AtomicBool,
    interruptions: AtomicU64,
    armed: AtomicUsize,
    /// How often a finished read asked to arm the monitor again.
    checks: AtomicUsize,
    disarmed: AtomicUsize,
    session: Mutex<Option<Control>>,
    disarmed_after_close: AtomicBool,
}

impl Person {
    fn does(&self, what: Interruption) {
        self.interruptions.fetch_add(1, Ordering::SeqCst);
        let monitor = self.monitor.lock().unwrap().clone();
        monitor.expect("nothing watches")(what);
    }
}

struct Monitor(Arc<Person>);

impl LocalControl for Monitor {
    fn mark(&self) -> u64 {
        self.0.interruptions.load(Ordering::SeqCst)
    }

    fn ready(&self, mark: u64) -> bool {
        self.0.checks.fetch_add(1, Ordering::SeqCst);
        !self.0.holds_input.load(Ordering::SeqCst) && self.mark() == mark
    }

    fn input_idle(&self) -> bool {
        !self.0.holds_input.load(Ordering::SeqCst)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.0.disarmed.fetch_add(1, Ordering::SeqCst);
        let session = self.0.session.lock().unwrap();
        if session.as_ref().is_some_and(Control::closed) {
            self.0.disarmed_after_close.store(true, Ordering::SeqCst);
        }
    }
}

#[derive(Clone)]
struct Desktop {
    window: WindowBackend,
    person: Arc<Person>,
    log: Arc<Mutex<Vec<Entry>>>,
    revision: Arc<AtomicU64>,
    cleanups: Arc<AtomicUsize>,
    /// Writes that carry no operator command.
    outside: Arc<AtomicUsize>,
    activated: Arc<Mutex<Option<WindowTarget>>>,
    /// The last check of a read before it is published.
    sampled: Arc<Notify>,
    /// Holds this step after its press and before its proof.
    settle: Option<(usize, Gate)>,
    /// Panics at this step, after its press.
    crash: Option<usize>,
    /// Holds native cleanup after a cancelled press.
    cleanup: Option<Gate>,
    /// Holds every read after its Accessibility tree and before its pixels.
    pixels: Option<Gate>,
    change: Arc<Mutex<Option<Change>>>,
    weak: Arc<Mutex<Option<Weak>>>,
    jitter: Option<Arc<Mutex<Rng>>>,
}

impl Desktop {
    fn new() -> Self {
        Self::with(WindowBackend::new())
    }

    fn with(window: WindowBackend) -> Self {
        Self {
            window: WindowBackend {
                fault: Some(sequence::Fault::None),
                ..window
            },
            person: Arc::default(),
            log: Arc::default(),
            revision: Arc::default(),
            cleanups: Arc::default(),
            outside: Arc::default(),
            activated: Arc::default(),
            sampled: Arc::default(),
            settle: None,
            crash: None,
            cleanup: None,
            pixels: None,
            change: Arc::default(),
            weak: Arc::default(),
            jitter: None,
        }
    }

    fn presses(&self) -> Vec<(u64, usize)> {
        let log = self.log.lock().unwrap();
        let press = |entry: &Entry| match entry {
            Entry::Press { command, step } => Some((*command, *step)),
            _ => None,
        };
        log.iter().filter_map(press).collect()
    }

    fn note(&self, entry: Entry) {
        self.log.lock().unwrap().push(entry);
    }

    fn takes(&self, change: Change) -> bool {
        self.change
            .lock()
            .unwrap()
            .take_if(|next| *next == change)
            .is_some()
    }

    async fn finish_read(&self, state: &mut AppStateSnapshot) -> Result<(), BackendError> {
        early_read::publish(EarlyTree {
            snapshot_id: &state.snapshot_id,
            window_title: state
                .focused_app
                .as_ref()
                .and_then(|app| app.window_title.as_deref()),
            window_bounds: state
                .capture
                .as_ref()
                .and_then(|capture| capture.logical_rect.as_ref()),
            elements: &state.elements,
        });
        if let Some(gate) = &self.pixels {
            gate.pass().await;
        }
        self.wander().await;
        if self.takes(Change::Unreadable) {
            return Err(BackendError::new(
                BackendErrorCode::CaptureFrameBlank,
                "no pixels",
            ));
        }
        assert!(!self.takes(Change::Crash), "this read crashes");
        if self.takes(Change::MovedBack) {
            let capture = state.capture.as_mut().unwrap();
            let mut elsewhere = capture.logical_rect.clone().unwrap();
            elsewhere.x += 1.0;
            capture.source_logical_rect = Some(elsewhere);
        }
        Ok(())
    }

    fn sees(&self, change: Change) -> bool {
        *self.change.lock().unwrap() == Some(change)
    }

    /// Every observation has a mark, and the mark never changes by itself.
    fn mark(&self) -> Option<ObservationMark> {
        let mut mark = sequence::mark(&WindowBackend {
            fault: Some(sequence::Fault::Lose(usize::MAX, |_| {})),
            ..self.window.clone()
        })?;
        mark.authority.accessibility = *self.weak.lock().unwrap() != Some(Weak::ReadOnly);
        Some(mark)
    }

    fn count_outside(&self) -> ActionOutcome {
        self.outside.fetch_add(1, Ordering::SeqCst);
        success_outcome()
    }

    async fn press(
        &self,
        title: &str,
        step: usize,
        cancel: &CuaCancellation,
    ) -> Result<MacEffectReceipt, BackendError> {
        self.wander().await;
        let command = title.split(' ').next().unwrap().parse().unwrap();
        {
            // The check and the press are one native commit.
            let mut log = self.log.lock().unwrap();
            if cancel.is_cancelled() {
                return Err(BackendError::new(
                    BackendErrorCode::PermissionRequired,
                    "cancelled before the press",
                ));
            }
            log.push(Entry::Press { command, step });
        }
        assert_ne!(self.crash, Some(step), "this step crashes");
        if let Some((held, gate)) = &self.settle
            && *held == step
        {
            gate.pass().await;
        }
        self.wander().await;
        if cancel.is_cancelled() {
            if let Some(gate) = &self.cleanup {
                gate.pass().await;
            }
            self.cleanups.fetch_add(1, Ordering::SeqCst);
        }
        Ok(MacEffectReceipt {
            outcome: MacEffectOutcome::Verified,
            possible_write: true,
            revision: self.revision.fetch_add(1, Ordering::SeqCst) + 1,
            reads: 1,
            fallback_reads: 0,
        })
    }

    async fn wander(&self) {
        let Some(rng) = &self.jitter else { return };
        let turns = rng.lock().unwrap().below(12);
        for _ in 0..turns {
            tokio::task::yield_now().await;
        }
    }
}

#[async_trait::async_trait]
impl DesktopBackend for Desktop {
    fn supports_mac_cua(&self) -> bool {
        true
    }

    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        self.window.probe_environment().await
    }

    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        self.window.list_apps().await
    }

    async fn focused_window(&self) -> Result<Option<WindowInfo>, BackendError> {
        self.window.focused_window().await
    }

    async fn resolve_window_target(
        &self,
        target: &WindowTarget,
    ) -> Result<WindowInfo, BackendError> {
        self.wander().await;
        let titled = if target.title.as_deref() == Some("Other window") {
            "35"
        } else {
            "34"
        };
        let id = target.window_id.clone().unwrap_or_else(|| titled.into());
        let exact = WindowTarget {
            pid: Some(if id == "35" { 43 } else { 42 }),
            window_id: Some(id),
            ..Default::default()
        };
        self.window.resolve_window_target(&exact).await
    }

    async fn get_app_state(
        &self,
        app: Option<AppSelector>,
        mode: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        self.window.get_app_state(app, mode).await
    }

    async fn screenshot(
        &self,
        target: Option<WindowTarget>,
        display: Option<DisplayTarget>,
    ) -> Result<AppStateSnapshot, BackendError> {
        let mut state = self.window.screenshot(target, display).await?;
        // Only the Mac reads the tree and the pixels together.
        self.finish_read(&mut state).await?;
        Ok(state)
    }

    async fn get_app_state_for_window(
        &self,
        window: &WindowInfo,
        mode: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        let mut state = self.window.get_app_state_for_window(window, mode).await?;
        if mode == CaptureScreenMode::Always {
            self.finish_read(&mut state).await?;
        }
        if *self.weak.lock().unwrap() == Some(Weak::Truncated) {
            state.diagnostics.push(DiagnosticEntry {
                code: "AccessibilityTreeTruncated".into(),
                message: String::new(),
                details: None,
            });
        }
        Ok(state)
    }

    async fn open_observation(
        &self,
        _: &WindowInfo,
    ) -> Result<Option<ObservationMark>, BackendError> {
        Ok(self.mark())
    }

    async fn sample_observation(&self, _: &ObservationMark) -> Option<ObservationMark> {
        self.sampled.notify_one();
        self.mark()
    }

    async fn close_observation(
        &self,
        _: &AppStateSnapshot,
        opened: &ObservationMark,
    ) -> ObservationClose {
        let mut now = opened.clone();
        if self.takes(Change::Moved) {
            now.frame.x += 1.0;
        }
        let lost = self.takes(Change::LostConfidence);
        now.focused ^= lost;
        let attachments = if self.takes(Change::Sheet) {
            Evidence::Changed
        } else if lost {
            Evidence::Unconfirmed
        } else {
            Evidence::Unchanged
        };
        ObservationClose {
            now: Some(now),
            attachments,
            // Nothing ever confirms the pixels, so no read is ever verified.
            pixels: if self.sees(Change::Repaint) {
                Evidence::Changed
            } else {
                Evidence::Missing
            },
            semantics: if self.sees(Change::Controls) {
                Evidence::Changed
            } else if lost || self.sees(Change::Repaint) {
                Evidence::Missing
            } else {
                Evidence::Unchanged
            },
            effect_pending: lost,
        }
    }

    fn action_targeting(&self) -> ActionTargeting {
        ActionTargeting::RequestWindow
    }

    fn drag_stays_in_window(&self, request: &ActionRequest) -> bool {
        request.arguments["to_x"]
            .as_f64()
            .is_some_and(|x| x < 400.0)
    }

    async fn execute_action(&self, _: ActionRequest) -> Result<ActionOutcome, BackendError> {
        Ok(self.count_outside())
    }

    async fn activate_window(&self, target: WindowTarget) -> Result<ActionOutcome, BackendError> {
        *self.activated.lock().unwrap() = Some(target);
        Ok(self.count_outside())
    }

    async fn arm_local_control(
        &self,
        interrupted: OnInterrupt,
    ) -> Result<Box<dyn LocalControl>, Interruption> {
        self.wander().await;
        if let Some(why) = self.person.refuses.lock().unwrap().take() {
            return Err(why);
        }
        *self.person.monitor.lock().unwrap() = Some(interrupted);
        self.person.armed.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Monitor(self.person.clone())))
    }

    async fn execute_sequence_step(
        &self,
        dispatch: MacSequenceDispatch<'_>,
        cancel: CuaCancellation,
    ) -> Result<MacEffectReceipt, BackendError> {
        let step = dispatch.position;
        let title = dispatch.plan.steps[step].title().unwrap();
        self.press(title, step, &cancel).await
    }

    async fn drain_sequence(&self, pid: u32) -> Result<(), BackendError> {
        self.window.drain_sequence(pid).await
    }

    async fn execute_cua_action(
        &self,
        request: CuaBackendRequest,
        cancel: CuaCancellation,
    ) -> Result<CuaBackendResponse, BackendError> {
        let CuaBackendRequest::Window {
            operation: MacOperation::Press { element_index: 0 },
            effect: Some((MacEffect::WindowTitle { expected }, _)),
            background_only: false,
            ..
        } = &request
        else {
            return Ok(CuaBackendResponse::Window(Box::new(self.count_outside())));
        };
        let effect = self.press(expected, 0, &cancel).await?;
        let outcome = ActionOutcome {
            code: "Completed".into(),
            ..success_outcome()
        };
        Ok(CuaBackendResponse::Effect(Box::new(outcome), effect))
    }
}

/// A local stand-in for the host and its model provider.
struct Host<D = Desktop> {
    daemon: Arc<ServiceDaemon>,
    desktop: D,
    control: Control,
    consent: Consent,
    planner: Planner,
    events: Subscriber,
    seen: Vec<Kind>,
    /// Events before this one were already matched.
    next: usize,
    session: String,
    client: DuplexStream,
    served: JoinHandle<()>,
}

impl Host {
    async fn begin(desktop: Desktop) -> Self {
        let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
        Self::attach(desktop, daemon).await.unwrap()
    }

    async fn attach(desktop: Desktop, daemon: Arc<ServiceDaemon>) -> Result<Self, Refusal> {
        let host = Self::connect(desktop, daemon, window()).await?;
        *host.desktop.person.session.lock().unwrap() = Some(host.control.clone());
        Ok(host)
    }

    async fn authorized(desktop: Desktop) -> (Self, (Basis, String)) {
        let mut host = Self::begin(desktop).await;
        host.consent.authorize(Scope::Mutation, TTL);
        let ready = host.ready().await;
        (host, ready)
    }
}

impl<D> Host<D> {
    async fn connect(
        desktop: D,
        daemon: Arc<ServiceDaemon>,
        window: MacWindowTarget,
    ) -> Result<Self, Refusal> {
        let (operator, consent) =
            DRAG_CALLER.sync_scope(Some(OWNER), || daemon.begin_operator(window))?;
        let control = operator.control();
        let planner = operator.planner();
        let mut events = control.subscribe();
        let (_, first) = events.next().await;
        let (client, server) = tokio::io::duplex(64);
        let served = tokio::spawn({
            let daemon = daemon.clone();
            DRAG_CALLER.scope(Some(OWNER), async move {
                daemon.serve_operator(operator, server).await;
            })
        });
        Ok(Self {
            daemon,
            desktop,
            control,
            consent,
            planner,
            events,
            session: first[0].session.clone(),
            seen: first.into_iter().map(|event| event.event).collect(),
            next: 0,
            client,
            served,
        })
    }

    /// The first unmatched event that `find` accepts.
    async fn until<T>(&mut self, find: impl Fn(&Kind) -> Option<T>) -> T {
        tokio::time::timeout(LIMIT, async {
            loop {
                while let Some(kind) = self.seen.get(self.next) {
                    self.next += 1;
                    if let Some(found) = find(kind) {
                        return found;
                    }
                }
                let (missed, events) = self.events.next().await;
                assert_eq!(missed, 0);
                self.seen
                    .extend(events.into_iter().map(|event| event.event));
            }
        })
        .await
        .expect("the event never came")
    }

    /// Newer intent changes the basis of the last observation.
    fn current(&self) -> (Basis, String) {
        let mut basis = Basis::default();
        let mut snapshot = String::new();
        for kind in &self.seen {
            match kind {
                Kind::Revision { basis: new, .. } => basis = *new,
                Kind::Planning {
                    basis: new,
                    snapshot_id,
                }
                | Kind::Ready {
                    basis: new,
                    snapshot_id,
                    ..
                } => (basis, snapshot) = (*new, snapshot_id.clone()),
                _ => {}
            }
        }
        (basis, snapshot)
    }

    async fn ready(&mut self) -> (Basis, String) {
        self.finished().await.0
    }

    /// The finished observation, and whether the early read still holds.
    async fn finished(&mut self) -> ((Basis, String), bool) {
        self.until(|kind| match kind {
            Kind::Ready {
                basis,
                snapshot_id,
                early_read_holds,
                ..
            } => Some(((*basis, snapshot_id.clone()), *early_read_holds)),
            _ => None,
        })
        .await
    }

    async fn planning(&mut self) -> (Basis, String) {
        self.until(|kind| match kind {
            Kind::Planning { basis, snapshot_id } => Some((*basis, snapshot_id.clone())),
            _ => None,
        })
        .await
    }

    fn line(&self, body: Body) -> Vec<u8> {
        let message = Message {
            v: 1,
            session: self.session.clone(),
            body,
        };
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        line
    }

    async fn send(&mut self, body: Body) {
        let line = self.line(body);
        self.client.write_all(&line).await.unwrap();
    }

    async fn closed(&mut self) -> CloseReason {
        let reason = self.until(end).await;
        assert!(matches!(self.seen.last(), Some(Kind::Closed { .. })));
        tokio::time::timeout(LIMIT, &mut self.served)
            .await
            .unwrap()
            .unwrap();
        assert!(self.daemon.cua_cancellations.lock().unwrap().is_empty());
        reason
    }
}

/// The first word of every title names the command, so each press can be
/// traced to it. The text crosses UTF-8 boundaries.
fn propose(id: u64, seen: &(Basis, String)) -> Body {
    let steps = (0..4).map(|i| (i, format!("{id} Süd 東 {i}")));
    propose_presses(id, seen, &window(), steps)
}

/// One sequence of these buttons, each with the window title it must lead to.
fn propose_presses(
    id: u64,
    (basis, snapshot): &(Basis, String),
    window: &MacWindowTarget,
    presses: impl Iterator<Item = (usize, String)>,
) -> Body {
    let steps: Vec<_> = (11..)
        .zip(presses)
        .map(|(id, (element, title))| {
            json!({"id": id, "element_index": element,
                "effect": {"kind": "window_title", "expected": title}})
        })
        .collect();
    let plan = serde_json::from_value(json!({
        "kind": "sequence",
        "window": window,
        "snapshot_id": snapshot,
        "deadline_unix_ms": chrono::Utc::now().timestamp_millis() + 4_000,
        "background_only": false,
        "reversible_presses": KEYS,
        "steps": steps,
    }))
    .unwrap();
    Body::Propose {
        command: Box::new(Command {
            id,
            basis: *basis,
            plan,
        }),
    }
}

fn propose_press(id: u64, (basis, snapshot): &(Basis, String)) -> Body {
    let plan = serde_json::from_value(json!({
        "kind": "press",
        "window": window(),
        "snapshot_id": snapshot,
        "step": {"id": 11, "element_index": 0,
            "effect": {"kind": "window_title", "expected": format!("{id} Süd 東")}},
    }))
    .unwrap();
    Body::Propose {
        command: Box::new(Command {
            id,
            basis: *basis,
            plan,
        }),
    }
}

async fn until_queued(daemon: &ServiceDaemon) {
    tokio::time::timeout(LIMIT, async {
        while daemon.cua_cancellations.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

fn all(command: u64) -> Vec<(u64, usize)> {
    (0..4).map(|step| (command, step)).collect()
}

fn refused(kind: &Kind) -> Option<(u64, Refusal)> {
    match kind {
        Kind::Refused { command, reason } => Some((*command, *reason)),
        _ => None,
    }
}

fn paused(kind: &Kind) -> Option<PauseReason> {
    match kind {
        Kind::Paused { reason } => Some(*reason),
        _ => None,
    }
}

fn possible_write(kind: &Kind) -> Option<Option<u16>> {
    match kind {
        Kind::Unknown { possible_write, .. } => Some(*possible_write),
        _ => None,
    }
}

fn end(kind: &Kind) -> Option<CloseReason> {
    match kind {
        Kind::Closed { reason } => Some(*reason),
        _ => None,
    }
}

fn done(kind: &Kind) -> Option<u64> {
    match kind {
        Kind::Verified {
            command,
            remaining: 0,
            ..
        } => Some(*command),
        _ => None,
    }
}

#[tokio::test]
async fn operator_runs_one_fragmented_command_and_drops_its_replays() {
    let (mut host, ready) = Host::authorized(Desktop::new()).await;
    let mut rng = Rng(7);
    let line = host.line(propose(1, &ready));
    for twice in 0..2 {
        let mut rest = line.as_slice();
        while !rest.is_empty() {
            let (part, next) = rest.split_at(rest.len().min(1 + rng.below(9)));
            host.client.write_all(part).await.unwrap();
            tokio::task::yield_now().await;
            rest = next;
        }
        if twice == 0 {
            assert_eq!(host.until(done).await, 1);
        }
    }
    assert_eq!(host.until(refused).await, (1, Refusal::Duplicate));
    // A new ID does not make the old observation current.
    host.send(propose(2, &ready)).await;
    let (id, reason) = host.until(refused).await;
    assert_eq!(id, 2);
    assert!(matches!(reason, Refusal::Stale | Refusal::NotReady));
    assert_eq!(host.desktop.presses(), all(1));
    host.control.stop();
    assert_eq!(host.closed().await, CloseReason::Requested);
}

#[tokio::test]
async fn operator_never_runs_a_command_without_its_end() {
    let (mut host, ready) = Host::authorized(Desktop::new()).await;
    let line = host.line(propose(1, &ready));
    host.client
        .write_all(&line[..line.len() - 1])
        .await
        .unwrap();
    host.client.shutdown().await.unwrap();
    assert_eq!(host.closed().await, CloseReason::Disconnected);
    assert!(host.desktop.presses().is_empty());
}

#[tokio::test]
async fn operator_without_consent_reads_and_presses_nothing() {
    let mut host = Host::begin(Desktop::new()).await;
    host.consent.authorize(Scope::Preview, TTL);
    host.consent.authorize(Scope::Guidance, TTL);
    let basis = Basis::default();
    host.send(propose(1, &(basis, "guess".into()))).await;
    assert_eq!(host.until(refused).await, (1, Refusal::NotReady));
    assert_eq!(host.seen.len(), 2);
    host.send(Body::Stop {}).await;
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert!(host.desktop.presses().is_empty());
}

#[tokio::test]
async fn operator_revocation_bars_a_plan_that_was_ready_to_run() {
    let (mut host, ready) = Host::authorized(Desktop::new()).await;
    host.control.revoke(Scope::Mutation);
    host.send(propose(1, &ready)).await;
    assert_eq!(host.until(refused).await, (1, Refusal::NotReady));

    // A new grant starts from a new observation.
    host.consent.authorize(Scope::Mutation, TTL);
    let fresh = host.ready().await;
    host.send(propose(2, &ready)).await;
    assert_eq!(host.until(refused).await, (2, Refusal::Stale));
    host.send(propose(3, &fresh)).await;
    assert_eq!(host.until(done).await, 3);
    assert_eq!(host.desktop.presses(), all(3));
}

#[tokio::test]
async fn operator_steering_keeps_the_proof_in_flight_and_a_new_plan_can_follow() {
    let gate = Gate::default();
    let desktop = Desktop {
        settle: Some((1, gate.clone())),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop).await;
    host.send(propose(1, &ready)).await;
    gate.reached.notified().await;
    host.send(Body::Revise {}).await;
    host.until(|kind| matches!(kind, Kind::Revision { .. }).then_some(()))
        .await;
    gate.release.notify_one();
    let end = host
        .until(|kind| match kind {
            Kind::Superseded {
                verified, skipped, ..
            } => Some((verified.clone(), skipped.clone())),
            Kind::Unknown { .. } | Kind::Cancelled { .. } => panic!("{kind:?}"),
            _ => None,
        })
        .await;
    assert_eq!(end, (vec![11, 12], vec![13, 14]));
    assert_eq!(host.desktop.presses(), [(1, 0), (1, 1)]);

    let next = host.ready().await;
    host.send(propose(2, &next)).await;
    gate.reached.notified().await;
    gate.release.notify_one();
    assert_eq!(host.until(done).await, 2);
    assert_eq!(host.desktop.presses()[2..], all(2));
}

#[tokio::test]
async fn operator_stop_never_waits_for_the_desktop_lane() {
    let (mut host, ready) = Host::authorized(Desktop::new()).await;
    let daemon = host.daemon.clone();
    let lane = daemon.desktop_lane.lock().await;
    host.send(propose(1, &ready)).await;
    until_queued(&daemon).await;
    host.control.stop();
    // The session closes while another caller still holds the writer.
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert!(daemon.desktop_lane.try_lock().is_err());
    drop(lane);
    assert!(host.desktop.presses().is_empty());
    assert!(host.seen.iter().any(|kind| matches!(
        kind,
        Kind::Cancelled {
            reason: CancelReason::Interrupted,
            ..
        }
    )));
}

#[tokio::test]
async fn operator_stop_during_cleanup_keeps_the_slot_until_the_drain() {
    let (settle, cleanup) = (Gate::default(), Gate::default());
    let desktop = Desktop {
        settle: Some((2, settle.clone())),
        cleanup: Some(cleanup.clone()),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop.clone()).await;
    host.send(propose(1, &ready)).await;
    settle.reached.notified().await;
    host.control.stop();
    settle.release.notify_one();
    cleanup.reached.notified().await;

    // A second stop, a lost host and a new session all arrive mid-cleanup.
    host.control.stop();
    host.client.shutdown().await.unwrap();
    assert!(!host.control.closed());
    let early = Host::attach(desktop.clone(), host.daemon.clone()).await;
    assert_eq!(early.err(), Some(Refusal::Busy));

    cleanup.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert_eq!(desktop.cleanups.load(Ordering::SeqCst), 1);
    assert_eq!(desktop.presses(), [(1, 0), (1, 1), (1, 2)]);
    assert!(matches!(
        &host.seen[host.seen.len() - 2],
        Kind::Unknown { verified, possible_write: Some(13), skipped, .. }
            if *verified == [11, 12] && *skipped == [14]
    ));
    assert!(Host::attach(desktop, host.daemon.clone()).await.is_ok());
}

#[tokio::test]
async fn operator_losing_its_server_counts_as_a_possible_write() {
    let gate = Gate::default();
    let desktop = Desktop {
        settle: Some((1, gate.clone())),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop.clone()).await;
    host.send(propose(1, &ready)).await;
    gate.reached.notified().await;
    host.served.abort();
    assert!((&mut host.served).await.unwrap_err().is_cancelled());

    // The press goes on without its transport, so nothing is free yet.
    assert!(host.control.over() && !host.control.closed());
    assert!(host.daemon.desktop_lane.try_lock().is_err());
    let early = Host::attach(desktop.clone(), host.daemon.clone()).await;
    assert_eq!(early.err(), Some(Refusal::Busy));

    gate.release.notify_one();
    assert_eq!(host.until(possible_write).await, Some(12));
    assert_eq!(host.until(end).await, CloseReason::Disconnected);
    assert!(host.daemon.desktop_lane.try_lock().is_ok());
    assert_eq!(desktop.presses(), [(1, 0), (1, 1)]);
    assert!(Host::attach(desktop, host.daemon.clone()).await.is_ok());
}

#[tokio::test]
async fn operator_counts_a_crashed_step_as_a_possible_write() {
    let desktop = Desktop {
        crash: Some(1),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop).await;
    host.send(propose(1, &ready)).await;
    let lost = host
        .until(|kind| match kind {
            Kind::Unknown {
                verified,
                possible_write,
                skipped,
                ..
            } => Some((verified.clone(), *possible_write, skipped.clone())),
            _ => None,
        })
        .await;
    assert_eq!(lost, (vec![11], Some(12), vec![13, 14]));
    assert_eq!(host.closed().await, CloseReason::UncertainWrite);
    assert_eq!(host.desktop.presses(), [(1, 0), (1, 1)]);
}

#[tokio::test]
async fn operator_stop_during_a_read_keeps_the_slot_until_the_drain() {
    let (mut host, gate, _) = planned_early().await;
    let desktop = host.desktop.clone();
    host.control.stop();
    // The stop itself waits for nothing.
    assert!(host.control.over() && host.daemon.reserved_window().is_none());

    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(!host.control.closed());
    assert_eq!(desktop.person.disarmed.load(Ordering::SeqCst), 0);
    let early = Host::attach(desktop.clone(), host.daemon.clone()).await;
    assert_eq!(early.err(), Some(Refusal::Busy));

    gate.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert_eq!(desktop.person.disarmed.load(Ordering::SeqCst), 1);
    assert!(!desktop.person.disarmed_after_close.load(Ordering::SeqCst));
    assert!(Host::attach(desktop, host.daemon.clone()).await.is_ok());
}

#[tokio::test]
async fn operator_frees_everything_when_a_read_crashes() {
    let (mut host, gate, _) = planned_early().await;
    let desktop = host.desktop.clone();
    *desktop.change.lock().unwrap() = Some(Change::Crash);
    gate.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Disconnected);
    assert_eq!(desktop.person.disarmed.load(Ordering::SeqCst), 1);
    assert!(!desktop.person.disarmed_after_close.load(Ordering::SeqCst));
    assert!(host.daemon.desktop_lane.try_lock().is_ok());
    assert!(Host::attach(desktop, host.daemon.clone()).await.is_ok());
}

#[tokio::test]
async fn operator_read_that_never_ends_gives_up_at_its_deadline() {
    let deadline = Duration::from_millis(CUA_SERVICE_MAX_DEADLINE_MS.into());
    for stopped in [false, true] {
        let (mut host, gate, _) = planned_early().await;
        if stopped {
            host.control.stop();
        }
        assert!(host.daemon.desktop_lane.try_lock().is_err());
        tokio::time::pause();
        tokio::time::advance(deadline).await;
        tokio::time::resume();
        if stopped {
            assert_eq!(host.closed().await, CloseReason::Requested);
        } else {
            assert_eq!(host.until(paused).await, PauseReason::ObservationFailed);
        }
        assert!(host.daemon.desktop_lane.try_lock().is_ok());
        if !stopped {
            host.consent.resume().unwrap();
            gate.reached.notified().await;
            gate.release.notify_one();
            let ready = host.ready().await;
            host.send(propose(2, &ready)).await;
            assert_eq!(host.until(done).await, 2);
        }
    }
}

#[tokio::test]
async fn operator_keeps_the_daemon_alive_until_it_has_drained() {
    let gate = Gate::default();
    let desktop = Desktop {
        settle: Some((0, gate.clone())),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop).await;
    host.send(propose_press(1, &ready)).await;
    gate.reached.notified().await;
    host.served.abort();
    assert!((&mut host.served).await.unwrap_err().is_cancelled());
    let connections = ConnectionTracker::default();
    tokio::time::pause();
    tokio::time::advance(IDLE_TIMEOUT).await;
    tokio::time::resume();
    let daemon = host.daemon.clone();
    assert!(!host.control.closed());
    assert!(!daemon_idle_timed_out(&daemon, &connections).await);

    gate.release.notify_one();
    assert_eq!(host.until(end).await, CloseReason::Disconnected);
    assert!(daemon_idle_timed_out(&daemon, &connections).await);
}

/// Offers far more than a closing session may take.
async fn flood(host: &mut Host) {
    let mut taken = 0;
    for _ in 0..2_000 {
        let write = host.client.write(&[b'\n'; 64]).now_or_never();
        taken += write.map_or(0, Result::unwrap);
        tokio::task::yield_now().await;
    }
    // One read that ends the session, and what the pipe itself holds.
    assert!(taken <= 256, "took {taken} bytes");
}

#[tokio::test]
async fn operator_takes_no_input_once_it_is_closing() {
    let gate = Gate::default();
    let desktop = Desktop {
        settle: Some((0, gate.clone())),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop).await;
    host.send(propose(1, &ready)).await;
    gate.reached.notified().await;
    flood(&mut host).await;
    assert!(!host.control.closed());
    gate.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Malformed);
    assert_eq!(host.desktop.presses(), [(1, 0)]);

    for stopped in [false, true] {
        let (mut host, gate, _) = planned_early().await;
        if stopped {
            host.control.stop();
        }
        flood(&mut host).await;
        assert!(!host.control.closed());
        gate.release.notify_one();
        let reason = if stopped {
            CloseReason::Requested
        } else {
            CloseReason::Malformed
        };
        assert_eq!(host.closed().await, reason);
    }
}

#[tokio::test]
async fn operator_grant_expiry_cancels_a_press_without_another_event() {
    let gate = Gate::default();
    let desktop = Desktop {
        settle: Some((0, gate.clone())),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop).await;
    host.send(propose_press(1, &ready)).await;
    gate.reached.notified().await;

    // The renewal ends before the press's own deadline.
    tokio::time::pause();
    let short = Duration::from_secs(1);
    host.consent.authorize(Scope::Mutation, short);
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(short).await;
    let expired = |kind: &Kind| {
        let expired = Cause::Expired;
        matches!(kind, Kind::Revision { cause, .. } if *cause == expired).then_some(())
    };
    host.until(expired).await;
    gate.release.notify_one();
    assert_eq!(host.until(possible_write).await, Some(11));
    assert_eq!(host.closed().await, CloseReason::UncertainWrite);
}

#[tokio::test]
async fn operator_slot_frees_itself_when_nobody_serves_an_idle_session() {
    let daemon = Arc::new(daemon_with_backend(Box::new(Desktop::new())));
    let begin = || DRAG_CALLER.sync_scope(Some(OWNER), || daemon.begin_operator(window()));
    let _unserved = begin().unwrap();
    assert_eq!(begin().err(), Some(Refusal::Busy));
    tokio::time::pause();
    tokio::time::advance(IDLE).await;
    assert!(begin().is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn operator_slot_admits_one_of_two_racing_callers() {
    let daemon = Arc::new(daemon_with_backend(Box::new(Desktop::new())));
    for _ in 0..200 {
        let start = Arc::new(tokio::sync::Barrier::new(2));
        let race = |owner| {
            let (daemon, start) = (daemon.clone(), start.clone());
            tokio::spawn(async move {
                start.wait().await;
                DRAG_CALLER.sync_scope(Some(owner), || daemon.begin_operator(window()))
            })
        };
        let (a, b) = tokio::join!(race((15, 1)), race((16, 1)));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(a.err().or(b.err()), Some(Refusal::Busy));
    }
    assert_eq!(
        daemon.begin_operator(window()).err(),
        Some(Refusal::NotOwner)
    );
}

#[tokio::test]
async fn operator_serves_only_the_caller_that_began_it() {
    let desktop = Desktop::new();
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let (operator, consent) = DRAG_CALLER
        .sync_scope(Some(OWNER), || daemon.begin_operator(window()))
        .unwrap();
    let control = operator.control();
    let mut events = control.subscribe();
    let (mut client, server) = tokio::io::duplex(4096);
    let served = tokio::spawn({
        let daemon = daemon.clone();
        DRAG_CALLER.scope(Some((16, 1)), async move {
            daemon.serve_operator(operator, server).await;
        })
    });
    consent.authorize(Scope::Mutation, TTL);
    let (session, ready) = tokio::time::timeout(LIMIT, async {
        loop {
            for event in events.next().await.1 {
                if let Kind::Ready {
                    basis, snapshot_id, ..
                } = event.event
                {
                    return (event.session, (basis, snapshot_id));
                }
            }
        }
    })
    .await
    .unwrap();
    let message = Message {
        v: 1,
        session,
        body: propose(1, &ready),
    };
    let mut line = serde_json::to_vec(&message).unwrap();
    line.push(b'\n');
    client.write_all(&line).await.unwrap();
    tokio::time::timeout(LIMIT, served).await.unwrap().unwrap();
    assert!(control.closed());
    assert!(desktop.presses().is_empty());
}

#[tokio::test]
async fn operator_ignores_a_reader_that_never_reads() {
    let (mut host, mut ready) = Host::authorized(Desktop::new()).await;
    let mut slow = host.control.subscribe();
    for id in 1..=20 {
        host.send(propose(id, &ready)).await;
        assert_eq!(host.until(done).await, id);
        ready = host.ready().await;
    }
    assert_eq!(host.desktop.presses().len(), 80);
    host.control.stop();
    host.closed().await;
    let (missed, events) = slow.next().await;
    assert_eq!(events.len(), JOURNAL);
    assert_eq!(missed, host.seen.len() as u64 - JOURNAL as u64);
    assert!(matches!(events.last().unwrap().event, Kind::Closed { .. }));
}

#[tokio::test]
async fn operator_single_press_proves_its_effect_and_never_repeats() {
    let (mut host, ready) = Host::authorized(Desktop::new()).await;
    host.send(propose_press(1, &ready)).await;
    let step = host
        .until(|kind| match kind {
            Kind::Verified {
                step, remaining: 0, ..
            } => Some(step.clone()),
            _ => None,
        })
        .await;
    assert_eq!((step.id, step.effect.revision), (11, 1));
    let fresh = host.ready().await;
    host.send(propose_press(1, &fresh)).await;
    assert_eq!(host.until(refused).await, (1, Refusal::Duplicate));
    host.send(propose_press(2, &ready)).await;
    assert_eq!(host.until(refused).await, (2, Refusal::Stale));
    assert_eq!(host.desktop.presses(), [(1, 0)]);
    assert_eq!(host.desktop.outside.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn operator_steering_withdraws_a_queued_press_and_keeps_one_in_flight() {
    let gate = Gate::default();
    let desktop = Desktop {
        settle: Some((0, gate.clone())),
        ..Desktop::new()
    };
    let (mut host, ready) = Host::authorized(desktop).await;
    let revised = |kind: &Kind| matches!(kind, Kind::Revision { .. }).then_some(());
    let daemon = host.daemon.clone();
    let lane = daemon.desktop_lane.lock().await;
    host.send(propose_press(1, &ready)).await;
    until_queued(&daemon).await;
    host.send(Body::Revise {}).await;
    host.until(revised).await;
    drop(lane);
    let withdrawn = |kind: &Kind| match kind {
        Kind::Superseded {
            command, skipped, ..
        } => Some((*command, skipped.clone())),
        _ => None,
    };
    assert_eq!(host.until(withdrawn).await, (1, vec![11]));
    assert!(host.desktop.presses().is_empty());

    let next = host.ready().await;
    host.send(propose_press(2, &next)).await;
    gate.reached.notified().await;
    host.send(Body::Revise {}).await;
    host.until(revised).await;
    gate.release.notify_one();
    let proven = |kind: &Kind| match kind {
        Kind::Verified {
            command,
            after_intent,
            ..
        } => Some((*command, *after_intent)),
        _ => None,
    };
    assert_eq!(host.until(proven).await, (2, true));

    let next = host.ready().await;
    host.send(propose_press(3, &next)).await;
    gate.reached.notified().await;
    host.control.stop();
    gate.release.notify_one();
    assert_eq!(host.until(possible_write).await, Some(11));
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert_eq!(host.desktop.presses(), [(2, 0), (3, 0)]);
}

/// Holds a read that has its Accessibility tree and no pixels yet, and returns
/// what a host can plan from. Sending that plan now gets it refused.
async fn planned_early() -> (Host, Gate, (Basis, String)) {
    let gate = Gate::default();
    let mut host = Host::begin(Desktop {
        pixels: Some(gate.clone()),
        ..Desktop::new()
    })
    .await;
    host.consent.authorize(Scope::Mutation, TTL);
    gate.reached.notified().await;
    let early = host.planning().await;
    let controls = host.planner.controls(&early.1).unwrap();
    let names: Vec<_> = controls.controls.iter().map(|c| c.name.clone()).collect();
    assert_eq!(names[..2], [Some("North".into()), Some("South".into())]);

    host.send(propose(1, &early)).await;
    assert_eq!(host.until(refused).await, (1, Refusal::NotReady));
    (host, gate, early)
}

#[tokio::test]
async fn operator_runs_an_early_plan_once_ready_says_that_it_holds() {
    // Less evidence is no difference. Every press still checks its live target.
    for change in [None, Some(Change::LostConfidence)] {
        let (mut host, gate, early) = planned_early().await;
        *host.desktop.change.lock().unwrap() = change;
        gate.release.notify_one();
        assert_eq!(host.finished().await, (early.clone(), true), "{change:?}");
        assert!(host.desktop.change.lock().unwrap().is_none(), "{change:?}");
        assert!(host.desktop.presses().is_empty(), "{change:?}");

        host.send(propose(2, &early)).await;
        assert_eq!(host.until(done).await, 2, "{change:?}");
        assert_eq!(host.desktop.presses(), all(2), "{change:?}");
    }
}

#[tokio::test]
async fn operator_refuses_an_early_plan_when_the_window_changed_under_it() {
    // The service accepts a second read in a row that saw a change.
    for (change, lasts) in [
        (Change::Controls, false),
        (Change::Controls, true),
        (Change::Repaint, false),
        (Change::Repaint, true),
        (Change::MovedBack, true),
        (Change::Moved, false),
        (Change::Sheet, false),
    ] {
        let name = format!("{change:?}, lasts: {lasts}");
        let (mut host, gate, first) = planned_early().await;
        *host.desktop.change.lock().unwrap() = Some(change);
        gate.release.notify_one();
        let mut early = first.clone();
        if change != Change::MovedBack {
            // The service discards that read and takes a new one.
            early = host.planning().await;
            assert_ne!(early.1, first.1, "{name}");
            gate.reached.notified().await;
            if !lasts {
                *host.desktop.change.lock().unwrap() = None;
            }
            gate.release.notify_one();
        }
        // After a repeat, the flag speaks for the second early read.
        let (ready, holds) = host.finished().await;
        assert_eq!(holds, !lasts, "{name}");
        assert_eq!(ready == early, holds, "{name}");

        // A host that sends an old plan anyway presses nothing.
        host.send(propose(2, &first)).await;
        let sent = host.until(refused).await;
        assert_eq!(sent, (2, Refusal::Stale), "{name}");
        if !holds {
            host.send(propose(3, &early)).await;
            let sent = host.until(refused).await;
            assert_eq!(sent, (3, Refusal::Stale), "{name}");
        }
        assert!(host.desktop.presses().is_empty(), "{name}");
        host.send(propose(4, &ready)).await;
        assert_eq!(host.until(done).await, 4, "{name}");
        assert_eq!(host.desktop.presses(), all(4), "{name}");
    }
}

#[tokio::test]
async fn operator_refuses_an_early_plan_after_a_failed_read_or_a_stop() {
    let (mut host, gate, early) = planned_early().await;
    *host.desktop.change.lock().unwrap() = Some(Change::Unreadable);
    gate.release.notify_one();
    assert_eq!(host.until(paused).await, PauseReason::ObservationFailed);
    host.consent.resume().unwrap();
    gate.reached.notified().await;
    gate.release.notify_one();
    host.ready().await;
    host.send(propose(2, &early)).await;
    assert_eq!(host.until(refused).await, (2, Refusal::Stale));
    assert!(host.desktop.presses().is_empty());

    let (mut host, gate, _) = planned_early().await;
    host.control.stop();
    gate.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert!(host.desktop.presses().is_empty());
}

/// The session may not ask for more than a sequence does, or an ordinary
/// window would never qualify. It may not ask for less either.
#[tokio::test]
async fn operator_needs_the_same_observation_as_any_sequence() {
    let (mut host, ready) = Host::authorized(Desktop::new()).await;
    let shown = |kind: &Kind| match kind {
        Kind::Ready { appshot_id, .. } => Some(appshot_id.clone()),
        _ => None,
    };
    let appshot = host.seen.iter().find_map(shown).unwrap();
    let status = {
        let snapshots = host.daemon.snapshots.lock().await;
        let shot = snapshots.appshot(&appshot).unwrap();
        shot.observation.clone().unwrap()
    };
    assert_eq!(status.confidence, ObservationConfidence::Unverified);
    assert_eq!(status.causes, [ObservationCause::FrameFenceUnavailable]);
    host.send(propose(1, &ready)).await;
    assert_eq!(host.until(done).await, 1);

    let (_, sequence) = WRITES[2];
    for weak in [None, Some(Weak::ReadOnly), Some(Weak::Truncated)] {
        let desktop = Desktop::new();
        *desktop.weak.lock().unwrap() = weak;
        let daemon = daemon_with_backend(Box::new(desktop.clone()));
        let shot = observed(&daemon, window()).await;
        daemon.handle(request(&sequence(&shot))).await;
        assert_eq!(desktop.presses().is_empty(), weak.is_some(), "{weak:?}");

        let mut host = Host::begin(desktop).await;
        host.consent.authorize(Scope::Mutation, TTL);
        if weak.is_some() {
            let reason = host.until(paused).await;
            assert_eq!(reason, PauseReason::ObservationFailed, "{weak:?}");
        } else {
            host.ready().await;
        }
    }
}

#[tokio::test]
async fn operator_escape_stops_at_once_and_activity_pauses_until_a_resume() {
    for (what, reason) in [
        (Interruption::Escape, CloseReason::Escape),
        (Interruption::Lost, CloseReason::MonitorLost),
    ] {
        let (mut host, gate, _) = planned_early().await;
        host.desktop.person.does(what);
        // Nothing else has run since, so this needed no task or queue.
        assert!(host.control.over());
        gate.release.notify_one();
        assert_eq!(host.closed().await, reason);
        assert!(host.desktop.presses().is_empty());
    }

    let (mut host, gate, _) = planned_early().await;
    for _ in 0..2 {
        host.desktop.person.does(Interruption::Activity);
        assert_eq!(host.until(paused).await, PauseReason::Activity);
        host.consent.resume().unwrap();
        // The interrupted read drains before the next one starts.
        gate.release.notify_one();
        gate.reached.notified().await;
    }
    let person = host.desktop.person.clone();
    let interrupted = person.checks.load(Ordering::SeqCst);
    assert_eq!(interrupted, 0, "an interrupted read armed the monitor");
    gate.release.notify_one();
    let ready = host.ready().await;
    assert_eq!(person.checks.load(Ordering::SeqCst), 1);
    assert!(host.desktop.presses().is_empty());
    host.send(propose(3, &ready)).await;
    assert_eq!(host.until(done).await, 3);
    assert_eq!(host.desktop.presses(), all(3));
    assert_eq!(person.armed.load(Ordering::SeqCst), 1);
    host.control.stop();
    gate.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert_eq!(person.disarmed.load(Ordering::SeqCst), 1);
}

/// Such a read still succeeds, because it no longer looks for a stop.
#[tokio::test]
async fn operator_never_arms_the_monitor_for_a_read_that_a_pause_overtook() {
    let (mut host, gate, early) = planned_early().await;
    let daemon = host.daemon.clone();
    let publishing = daemon.snapshots.lock().await;
    gate.release.notify_one();
    let sampled = host.desktop.sampled.clone();
    tokio::time::timeout(LIMIT, sampled.notified())
        .await
        .unwrap();
    host.control.pause(PauseReason::Requested);
    drop(publishing);
    assert_eq!(host.until(paused).await, PauseReason::Requested);

    drop(daemon.desktop_lane.lock().await);
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(daemon.snapshots.lock().await.get(&early.1).is_some());
    assert_eq!(host.desktop.person.checks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn operator_works_only_while_something_watches_for_the_person() {
    let desktop = Desktop::new();
    let person = desktop.person.clone();
    let mut host = Host::begin(desktop).await;
    tokio::task::yield_now().await;
    assert_eq!(person.armed.load(Ordering::SeqCst), 0, "nobody consented");

    *person.refuses.lock().unwrap() = Some(Interruption::Lost);
    host.consent.authorize(Scope::Mutation, TTL);
    assert_eq!(host.until(paused).await, PauseReason::Unmonitored);
    *person.refuses.lock().unwrap() = Some(Interruption::Activity);
    host.consent.resume().unwrap();
    assert_eq!(host.until(paused).await, PauseReason::Activity);

    // The monitor arms, but a key is still down when the read ends.
    person.holds_input.store(true, Ordering::SeqCst);
    host.consent.resume().unwrap();
    assert_eq!(host.until(paused).await, PauseReason::Activity);
    person.holds_input.store(false, Ordering::SeqCst);
    host.consent.resume().unwrap();
    let ready = host.ready().await;
    assert_eq!(person.armed.load(Ordering::SeqCst), 1);
    host.send(propose(1, &ready)).await;
    assert_eq!(host.until(done).await, 1);

    // Escape is a stop even before the monitor could report it.
    let mut host = Host::begin(Desktop::new()).await;
    let person = host.desktop.person.clone();
    *person.refuses.lock().unwrap() = Some(Interruption::Escape);
    host.consent.authorize(Scope::Mutation, TTL);
    assert_eq!(host.closed().await, CloseReason::Escape);
    assert_eq!(person.armed.load(Ordering::SeqCst), 0);
}

type Write = fn(&AppShotEnvelope) -> serde_json::Value;

/// Every request that can write to the shared window for another caller. The
/// service refuses the raw `click`, `drag`, `move`, `press_key`, `scroll` and
/// `type_text` requests on a Mac, with or without a session. A drag between
/// windows needs two observations and has its own check below.
const WRITES: [(&str, Write); 7] = [
    ("mac_action", |shot| {
        outside(
            shot,
            json!({"type": "mac_action", "window": window(),
                "operation": {"kind": "click", "x": 5, "y": 1}}),
        )
    }),
    ("checked press", |shot| {
        outside(
            shot,
            json!({"type": "mac_action", "window": window(),
                "operation": {"kind": "press", "element_index": 0},
                "effect": {"kind": "window_title", "expected": "0 outside"}}),
        )
    }),
    ("mac_sequence", |shot| {
        let basis = Basis::default();
        let snapshot = shot.action_snapshot.snapshot_id.clone();
        let Body::Propose { command } = propose(0, &(basis, snapshot)) else {
            unreachable!()
        };
        let mut plan = serde_json::to_value(command.plan).unwrap();
        plan.as_object_mut().unwrap().remove("kind");
        let mut frame = outside(shot, json!({"type": "mac_sequence", "plan": plan}));
        frame.as_object_mut().unwrap().remove("snapshot_id");
        frame
    }),
    ("desktop action", |shot| {
        desktop_action(shot, ActionName::Click, json!({"x": 5.0, "y": 1.0}))
    }),
    ("desktop drag", |shot| {
        let ends = json!({"x": 5.0, "y": 1.0, "to_x": 9.0, "to_y": 1.0});
        desktop_action(shot, ActionName::Drag, ends)
    }),
    ("mcp action", |shot| {
        through_mcp(desktop_action(
            shot,
            ActionName::Click,
            json!({"x": 5.0, "y": 1.0}),
        ))
    }),
    ("activation by title", |_| activation("Fake window")),
];

fn activation(title: &str) -> serde_json::Value {
    serde_json::to_value(ServiceRequest::ActivateWindow {
        target: WindowTarget {
            title: Some(title.into()),
            ..Default::default()
        },
        context: None,
        background_only: false,
    })
    .unwrap()
}

fn desktop_action(
    shot: &AppShotEnvelope,
    action: ActionName,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let mut request = super::super::request(action, arguments);
    request.appshot_id = Some(shot.appshot_id.clone());
    request.snapshot_id = Some(shot.action_snapshot.snapshot_id.clone());
    serde_json::to_value(ServiceRequest::ExecuteAction {
        request: Box::new(request),
    })
    .unwrap()
}

fn through_mcp(mut frame: serde_json::Value) -> serde_json::Value {
    frame["type"] = json!("mcp_action");
    frame
}

fn outside(shot: &AppShotEnvelope, mut frame: serde_json::Value) -> serde_json::Value {
    frame["context"] = json!({"session_id": "ours", "turn_id": "outside",
        "appshot_id": shot.appshot_id});
    frame["snapshot_id"] = json!(shot.action_snapshot.snapshot_id);
    frame
}

/// Observing must work for every caller at any time.
async fn observed(daemon: &ServiceDaemon, window: MacWindowTarget) -> AppShotEnvelope {
    let mut read = capture();
    let ServiceRequest::MacAppShot { target, flags, .. } = &mut read else {
        unreachable!()
    };
    // The fake describes the other window through its pixel path only.
    flags.include_ax_text = window.window_id == "34";
    *target = Some(window);
    let ServiceResponse::AppShotCapture { result } = daemon.handle(read).await else {
        panic!("a read was refused")
    };
    *result.appshot.unwrap()
}

async fn try_writes(desktop: &Desktop, daemon: &ServiceDaemon, allowed: bool, when: &str) {
    let written = || desktop.outside.load(Ordering::SeqCst) + desktop.presses().len();
    for (name, frame) in WRITES {
        let shot = observed(daemon, window()).await;
        let before = written();
        let reply = daemon.handle(request(&frame(&shot))).await;
        if allowed {
            assert!(written() > before, "{name} {when}: {reply:?}");
        } else {
            assert_eq!(written(), before, "{name} {when}");
            let ServiceResponse::Error { code, .. } = reply else {
                panic!("{name} {when}: {reply:?}")
            };
            assert_eq!(code, "WindowInOperatorSession", "{name} {when}");
        }
    }
}

/// Nothing serves these sessions, so only the check itself can free the window.
#[tokio::test]
async fn operator_window_refuses_other_writers_only_while_its_grant_is_live() {
    let desktop = Desktop::new();
    let daemon = daemon_with_backend(Box::new(desktop.clone()));
    for end in ["revoke", "expiry", "stop", "crash", "idle"] {
        let (operator, consent) = DRAG_CALLER
            .sync_scope(Some(OWNER), || daemon.begin_operator(window()))
            .unwrap();
        let control = operator.control();
        let mut operator = Some(operator);
        consent.authorize(Scope::Preview, TTL);
        try_writes(&desktop, &daemon, true, "before consent").await;

        let grant = if end == "expiry" { TTL / 4 } else { TTL * 4 };
        consent.authorize(Scope::Mutation, grant);
        try_writes(&desktop, &daemon, false, "while granted").await;
        control.pause(PauseReason::Activity);
        try_writes(&desktop, &daemon, false, "while paused").await;

        // Another window keeps its turn, unless a drag ends in this one.
        let other = MacWindowTarget {
            window_id: "35".into(),
            pid: 43,
        };
        let shot = observed(&daemon, other.clone()).await;
        let mut frame = outside(&shot, json!({"type": "mac_action", "window": other}));
        frame["operation"] = json!({"kind": "drag_between", "from_x": 1, "from_y": 1,
            "to_x": 1, "to_y": 1, "destination": {"window_id": "34", "pid": 42,
                "appshot_id": "any", "snapshot_id": "any"}});
        let reply = daemon.handle(request(&frame)).await;
        refusal(reply, "WindowInOperatorSession");
        frame["operation"] = json!({"kind": "click", "x": 5, "y": 1});
        let before = desktop.outside.load(Ordering::SeqCst);
        let reply = daemon.handle(request(&frame)).await;
        assert!(
            matches!(reply, ServiceResponse::MacAction { .. }),
            "{reply:?}"
        );
        assert_eq!(desktop.outside.load(Ordering::SeqCst), before + 1);

        let wait = match end {
            "revoke" => {
                control.revoke(Scope::Mutation);
                None
            }
            "stop" => {
                control.stop();
                None
            }
            "crash" => {
                drop(operator.take());
                None
            }
            "expiry" => Some(grant),
            _ => Some(IDLE),
        };
        if let Some(wait) = wait {
            tokio::time::pause();
            tokio::time::advance(wait).await;
            tokio::time::resume();
        }
        try_writes(&desktop, &daemon, true, end).await;
        control.stop();
    }
    std::fs::remove_dir_all(&desktop.window.dir).unwrap();
}

#[tokio::test]
async fn operator_window_refuses_a_drag_that_could_drop_into_it() {
    let desktop = Desktop::new();
    let daemon = daemon_with_backend(Box::new(desktop.clone()));
    let (_operator, consent) = DRAG_CALLER
        .sync_scope(Some(OWNER), || daemon.begin_operator(window()))
        .unwrap();
    let other = MacWindowTarget {
        window_id: "35".into(),
        pid: 43,
    };
    for granted in [false, true] {
        if granted {
            consent.authorize(Scope::Mutation, TTL);
        }
        // The other window ends at 400.
        for (to_x, stays) in [(9.0, true), (500.0, false)] {
            for mcp in [false, true] {
                let shot = observed(&daemon, other.clone()).await;
                let ends = json!({"x": 5.0, "y": 1.0, "to_x": to_x, "to_y": 1.0});
                let mut frame = desktop_action(&shot, ActionName::Drag, ends);
                if mcp {
                    frame = through_mcp(frame);
                }
                let before = desktop.outside.load(Ordering::SeqCst);
                let reply = daemon.handle(request(&frame)).await;
                let wrote = desktop.outside.load(Ordering::SeqCst) - before;
                assert_eq!(wrote == 1, stays || !granted, "{to_x} {mcp} {reply:?}");
                if wrote == 0 {
                    let ServiceResponse::Error { code, .. } = reply else {
                        panic!("{reply:?}")
                    };
                    assert_eq!(code, "WindowInOperatorSession");
                }
            }
        }
    }
}

#[tokio::test]
async fn operator_window_is_never_the_one_that_an_unclear_target_reaches() {
    let desktop = Desktop::new();
    let daemon = daemon_with_backend(Box::new(desktop.clone()));
    assert!(daemon.check_reserved(None).is_ok());
    let (_operator, consent) = DRAG_CALLER
        .sync_scope(Some(OWNER), || daemon.begin_operator(window()))
        .unwrap();
    consent.authorize(Scope::Mutation, TTL);
    let code = |window| daemon.check_reserved(window).err().map(|error| error.code);
    assert_eq!(code(None), Some("WindowInOperatorSession"));
    assert_eq!(code(Some("34")), Some("WindowInOperatorSession"));
    assert_eq!(code(Some("35")), None);

    // A title can name the shared window by the time it is used again.
    let reply = daemon.handle(request(&activation("Other window"))).await;
    assert!(
        matches!(reply, ServiceResponse::ActivateWindow { .. }),
        "{reply:?}"
    );
    let exact = WindowTarget {
        window_id: Some("35".into()),
        pid: Some(43),
        ..Default::default()
    };
    assert_eq!(desktop.activated.lock().unwrap().take(), Some(exact));
}

#[tokio::test]
async fn operator_window_refuses_a_write_that_queued_before_consent() {
    let desktop = Desktop::new();
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let (_operator, consent) = DRAG_CALLER
        .sync_scope(Some(OWNER), || daemon.begin_operator(window()))
        .unwrap();
    let shot = observed(&daemon, window()).await;
    let frame = request(&WRITES[0].1(&shot));
    let lane = daemon.desktop_lane.lock().await;
    let queued = tokio::spawn({
        let daemon = daemon.clone();
        async move { daemon.handle(frame).await }
    });
    until_queued(&daemon).await;
    consent.authorize(Scope::Mutation, TTL);
    drop(lane);
    refusal(queued.await.unwrap(), "WindowInOperatorSession");
    assert_eq!(desktop.outside.load(Ordering::SeqCst), 0);
}

fn check_order(seed: u64, log: &[Entry]) {
    let mut newest = 0;
    let mut barred = 0;
    let mut in_flight = false;
    for (i, entry) in log.iter().enumerate() {
        match entry {
            Entry::Stopped { through } => (barred, in_flight) = (*through, false),
            Entry::Revised { through } if *through > barred => {
                (barred, in_flight) = (*through, true);
            }
            Entry::Revised { .. } => {}
            Entry::Press { command, .. } => {
                assert!(*command >= newest, "seed {seed}: out of order {log:?}");
                assert!(!log[..i].contains(entry), "seed {seed}: repeated {log:?}");
                if *command <= barred {
                    assert!(in_flight, "seed {seed}: stale press {log:?}");
                    in_flight = false;
                }
                newest = *command;
            }
        }
    }
}

#[tokio::test]
async fn operator_random_schedules_never_press_for_a_stale_command() {
    let window = WindowBackend::new();
    let (mut complete, mut partial, mut revised) = (0, 0, 0);
    for seed in 0..150 {
        let mut rng = Rng(seed);
        let desktop = Desktop {
            jitter: Some(Arc::new(Mutex::new(Rng(!seed)))),
            ..Desktop::with(window.clone())
        };
        let (mut host, mut old) = Host::authorized(desktop.clone()).await;
        let mut sent = 0;
        for _ in 0..16 {
            // A send fails once the session has closed.
            match rng.below(8) {
                0..=2 => {
                    sent += 1;
                    let line = host.line(propose(sent, &host.current()));
                    let _ = host.client.write_all(&line).await;
                }
                3 => {
                    sent += 1;
                    let line = host.line(propose(sent, &old));
                    let _ = host.client.write_all(&line).await;
                    old = host.current();
                }
                4 if sent > 0 => {
                    let line = host.line(propose(sent, &host.current()));
                    let _ = host.client.write_all(&line).await;
                }
                5 => {
                    let line = host.line(Body::Revise {});
                    let _ = host.client.write_all(&line).await;
                    let applied = |kind: &Kind| match kind {
                        Kind::Revision {
                            cause: Cause::Intent,
                            ..
                        }
                        | Kind::Closed { .. } => Some(()),
                        _ => None,
                    };
                    host.until(applied).await;
                    desktop.note(Entry::Revised { through: sent });
                    revised += 1;
                }
                6 => {
                    desktop.person.does(Interruption::Activity);
                    desktop.note(Entry::Stopped { through: sent });
                    while !host.control.closed() && host.consent.resume().is_err() {
                        tokio::task::yield_now().await;
                    }
                }
                _ => {
                    for _ in 0..rng.below(60) {
                        tokio::task::yield_now().await;
                    }
                }
            }
            // Take the events that are already there.
            if let Ok((_, events)) = tokio::time::timeout(Duration::ZERO, host.events.next()).await
            {
                host.seen
                    .extend(events.into_iter().map(|event| event.event));
            }
            if host.control.closed() {
                break;
            }
        }
        host.control.stop();
        desktop.note(Entry::Stopped { through: sent });
        tokio::time::timeout(LIMIT, &mut host.served)
            .await
            .unwrap()
            .unwrap();
        check_order(seed, &desktop.log.lock().unwrap());
        assert!(host.daemon.desktop_lane.try_lock().is_ok());
        for id in 1..=sent {
            match desktop.presses().iter().filter(|(c, _)| *c == id).count() {
                0 => {}
                4 => complete += 1,
                _ => partial += 1,
            }
        }
    }
    std::fs::remove_dir_all(&window.dir).unwrap();
    // The schedules must reach every outcome to mean anything.
    assert!(
        complete > 20 && partial > 20 && revised > 20,
        "{complete} complete, {partial} partial, {revised} revised"
    );
}

#[tokio::test]
async fn public_operator_session_full_lifecycle_foreign_isolation_and_settle_resume() {
    use sky_cua_platform::model::{
        MAC_OPERATOR_SESSION_V1, OperatorCommand, OperatorPlan, OperatorProposeStatus,
        OperatorRefusal, OperatorSessionAction, OperatorSessionMode, OperatorSessionPhase,
    };

    let desktop = Desktop::new();
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));

    // 1. Health advertises mac.operator_session.v1 on macOS-capable daemon.
    let ServiceResponse::Health { capabilities, .. } = daemon
        .handle_arc_with_peer(ServiceRequest::Health, None)
        .await
    else {
        panic!("expected Health");
    };
    assert!(capabilities.iter().any(|c| c == MAC_OPERATOR_SESSION_V1));

    let ctx = |turn: &str| CuaRequestContext {
        session_id: "public-op-test".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms: None,
    };

    // 2. Open in default Full mode immediately grants authority and returns Ready + controls.
    let ServiceResponse::MacOperatorSession { result: opened, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("open"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(60_000),
                    wait_ms: Some(2_000),
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected MacOperatorSession on open");
    };
    assert_eq!(opened.mode, OperatorSessionMode::Full);
    assert_eq!(opened.phase, OperatorSessionPhase::Ready);
    let token = opened
        .caller_token
        .clone()
        .expect("open must return caller_token");
    assert!(opened.controls.is_some());
    assert!(opened.snapshot_id.is_some());
    assert!(opened.appshot_id.is_some());
    assert_eq!(desktop.person.armed.load(Ordering::SeqCst), 1);

    // 3. Foreign caller cannot poll, propose, revise, pause, resume, or close.
    for (label, action) in [
        (
            "poll",
            OperatorSessionAction::Poll {
                session_id: opened.session_id.clone(),
                caller_token: "wrong-token".into(),
                after_seq: 0,
                wait_ms: 0,
                include_controls: true,
            },
        ),
        (
            "revise",
            OperatorSessionAction::Revise {
                session_id: opened.session_id.clone(),
                caller_token: "wrong-token".into(),
            },
        ),
        (
            "pause",
            OperatorSessionAction::Pause {
                session_id: opened.session_id.clone(),
                caller_token: "wrong-token".into(),
            },
        ),
        (
            "close",
            OperatorSessionAction::Close {
                session_id: opened.session_id.clone(),
                caller_token: "wrong-token".into(),
            },
        ),
    ] {
        let reply = daemon
            .handle_arc_with_peer(
                ServiceRequest::MacOperatorSession {
                    context: ctx(label),
                    action: Box::new(action),
                },
                None,
            )
            .await;
        match reply {
            ServiceResponse::Error { code, .. } => {
                assert_eq!(code, "SKY_CUA_OPERATOR_FOREIGN", "{label}");
            }
            other => panic!("expected foreign refusal for {label}, got {other:?}"),
        }
    }

    // 4. Propose a verified 4-press sequence with wait_ms and include_controls=true.
    let plan = sequence_plan(1, opened.snapshot_id.as_deref().unwrap());
    let ServiceResponse::MacOperatorSession {
        result: proposed, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("propose-1"),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command: Box::new(OperatorCommand {
                        id: 1,
                        basis: opened.basis,
                        plan: OperatorPlan::Sequence(plan),
                    }),
                    wait_ms: 3_000,
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected MacOperatorSession on propose");
    };
    let outcome = proposed.propose.expect("propose outcome");
    assert_eq!(outcome.status, OperatorProposeStatus::Verified);
    assert_eq!(outcome.verified.len(), 4);
    assert!(outcome.skipped.is_empty());
    assert_eq!(proposed.phase, OperatorSessionPhase::Ready);

    // 5. Simulate human activity pause -> Resume refuses while input is held -> succeeds once idle.
    let pre_pause_basis = proposed.basis;
    let pre_pause_snapshot = proposed.snapshot_id.clone().unwrap();
    desktop.person.holds_input.store(true, Ordering::SeqCst);
    desktop.person.does(Interruption::Activity);

    let ServiceResponse::MacOperatorSession { result: paused, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("poll-paused"),
                action: Box::new(OperatorSessionAction::Poll {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    after_seq: proposed.last_seq,
                    wait_ms: 500,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected paused poll");
    };
    assert_eq!(paused.phase, OperatorSessionPhase::Paused);

    // Held input refuses immediate resume (settle_ms=0).
    let held_reply = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("resume-held"),
                action: Box::new(OperatorSessionAction::Resume {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    settle_ms: Some(0),
                    wait_ms: Some(500),
                    include_controls: true,
                }),
            },
            None,
        )
        .await;
    match held_reply {
        ServiceResponse::Error { code, .. } => assert_eq!(code, "SKY_CUA_OPERATOR_INPUT_BUSY"),
        other => panic!("expected SKY_CUA_OPERATOR_INPUT_BUSY, got {other:?}"),
    }

    // Release input and resume directly with brief settle window.
    desktop.person.holds_input.store(false, Ordering::SeqCst);
    let ServiceResponse::MacOperatorSession {
        result: resumed, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("resume-ok"),
                action: Box::new(OperatorSessionAction::Resume {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    settle_ms: Some(50),
                    wait_ms: Some(2_000),
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected resumed session");
    };
    assert_eq!(resumed.phase, OperatorSessionPhase::Ready);
    assert!(resumed.basis.control > pre_pause_basis.control);

    // 6. Stale pre-pause basis is refused cleanly.
    let ServiceResponse::MacOperatorSession {
        result: stale_res, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("propose-stale"),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command: Box::new(OperatorCommand {
                        id: 2,
                        basis: pre_pause_basis,
                        plan: OperatorPlan::Sequence(sequence_plan(2, &pre_pause_snapshot)),
                    }),
                    wait_ms: 1_000,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected stale propose reply");
    };
    let stale_outcome = stale_res.propose.expect("stale propose outcome");
    assert_eq!(stale_outcome.status, OperatorProposeStatus::Refused);
    assert_eq!(stale_outcome.refusal, Some(OperatorRefusal::Stale));
    assert!(stale_outcome.verified.is_empty());

    // 7. Close drains cleanly and disarms the takeover monitor.
    let ServiceResponse::MacOperatorSession { result: closed, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("close"),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: opened.session_id.clone(),
                    caller_token: token,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected close response");
    };
    assert_eq!(closed.phase, OperatorSessionPhase::Closed);
    assert_eq!(desktop.person.disarmed.load(Ordering::SeqCst), 1);
    assert!(!daemon.has_operator());
}

#[tokio::test]
async fn public_operator_session_read_only_escape_and_non_mac_refusal() {
    use sky_cua_platform::model::{
        MAC_OPERATOR_SESSION_V1, OperatorCloseReason, OperatorCommand, OperatorEventKind,
        OperatorPlan, OperatorPress, OperatorProposeStatus, OperatorRefusal, OperatorSessionAction,
        OperatorSessionMode, OperatorSessionPhase,
    };

    let desktop = Desktop::new();
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let ctx = |turn: &str| CuaRequestContext {
        session_id: "ro-test".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms: None,
    };

    // Read-only session observes without arming takeover or reserving the window.
    let ServiceResponse::MacOperatorSession { result: ro, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("ro-open"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::ReadOnly,
                    ttl_ms: Some(30_000),
                    wait_ms: Some(1_000),
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected read_only open");
    };
    let ro_token = ro.caller_token.clone().expect("caller_token");
    assert_eq!(ro.mode, OperatorSessionMode::ReadOnly);
    assert_eq!(ro.phase, OperatorSessionPhase::Ready);
    assert!(ro.controls.is_some());
    assert_eq!(desktop.person.armed.load(Ordering::SeqCst), 0);
    assert!(daemon.check_reserved(Some("34")).is_ok());

    // Propose in read_only is refused with NoGrant and never touches the desktop writer.
    let ServiceResponse::MacOperatorSession {
        result: refused, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("ro-propose"),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: ro.session_id.clone(),
                    caller_token: ro_token.clone(),
                    command: Box::new(OperatorCommand {
                        id: 1,
                        basis: ro.basis,
                        plan: OperatorPlan::Press(OperatorPress {
                            window: window(),
                            snapshot_id: ro.snapshot_id.clone().unwrap(),
                            step: sky_cua_platform::model::MacSequenceStep {
                                id: 1,
                                element_index: 0,
                                effect: MacEffect::WindowTitle {
                                    expected: "North".into(),
                                },
                            },
                        }),
                    }),
                    wait_ms: 0,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected read_only propose refusal");
    };
    let outcome = refused.propose.expect("propose outcome");
    assert_eq!(outcome.status, OperatorProposeStatus::Refused);
    assert_eq!(outcome.refusal, Some(OperatorRefusal::NoGrant));
    assert!(desktop.presses().is_empty());

    // A full session can still open concurrently with a read_only session and Escape stops it.
    let ServiceResponse::MacOperatorSession { result: full, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("full-open"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(30_000),
                    wait_ms: Some(2_000),
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected full open alongside read_only");
    };
    let full_token = full.caller_token.clone().unwrap();
    desktop.person.does(Interruption::Escape);
    let ServiceResponse::MacOperatorSession {
        result: after_esc, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("poll-esc"),
                action: Box::new(OperatorSessionAction::Poll {
                    session_id: full.session_id.clone(),
                    caller_token: full_token,
                    after_seq: full.last_seq,
                    wait_ms: 1_000,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected escape poll");
    };
    assert_eq!(after_esc.phase, OperatorSessionPhase::Closed);
    assert!(after_esc.events.iter().any(|ev| matches!(
        ev.event,
        OperatorEventKind::Closed {
            reason: OperatorCloseReason::Escape
        }
    )));

    // Close read_only cleanly.
    let ServiceResponse::MacOperatorSession { result: closed, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("ro-close"),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: ro.session_id,
                    caller_token: ro_token,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected read_only close");
    };
    assert_eq!(closed.phase, OperatorSessionPhase::Closed);

    // Non-Mac daemon omits capability and refuses with SKY_CUA_TARGET_UNAVAILABLE.
    let non_mac = Arc::new(daemon_with_backend(Box::new(FakeBackend {
        snapshot: snapshot(None, vec![]),
        outcome: success_outcome(),
        presence: None,
        recorded_action: None,
    })));
    let ServiceResponse::Health { capabilities, .. } = non_mac
        .handle_arc_with_peer(ServiceRequest::Health, None)
        .await
    else {
        panic!("expected Health");
    };
    assert!(!capabilities.iter().any(|c| c == MAC_OPERATOR_SESSION_V1));
    let reply = non_mac
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("non-mac"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: None,
                    wait_ms: None,
                    include_controls: true,
                }),
            },
            None,
        )
        .await;
    match reply {
        ServiceResponse::Error { code, .. } => assert_eq!(code, "SKY_CUA_TARGET_UNAVAILABLE"),
        other => panic!("expected SKY_CUA_TARGET_UNAVAILABLE, got {other:?}"),
    }
}

#[tokio::test]
async fn public_operator_session_exposes_verified_prefix_on_cancel_and_expires_on_ttl() {
    use sky_cua_platform::model::{
        OperatorCommand, OperatorPlan, OperatorProposeStatus, OperatorSessionAction,
        OperatorSessionMode, OperatorSessionPhase,
    };

    let gate = Gate::default();
    let desktop = Desktop {
        settle: Some((1, gate.clone())),
        ..Desktop::new()
    };
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let ctx = |turn: &str| CuaRequestContext {
        session_id: "prefix-test".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms: None,
    };

    let ServiceResponse::MacOperatorSession { result: opened, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("open"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(30_000),
                    wait_ms: Some(2_000),
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected open");
    };
    let token = opened.caller_token.clone().unwrap();
    let plan = sequence_plan(1, opened.snapshot_id.as_deref().unwrap());

    // Start a 4-step sequence that pauses at step index 1 (second step), then cancel it.
    let opened_basis = opened.basis;
    let propose_task = tokio::spawn({
        let daemon = daemon.clone();
        let session_id = opened.session_id.clone();
        let token = token.clone();
        async move {
            daemon
                .handle_arc_with_peer(
                    ServiceRequest::MacOperatorSession {
                        context: CuaRequestContext {
                            session_id: "prefix-test".into(),
                            turn_id: "propose".into(),
                            appshot_id: None,
                            deadline_ms: None,
                        },
                        action: Box::new(OperatorSessionAction::Propose {
                            session_id,
                            caller_token: token,
                            command: Box::new(OperatorCommand {
                                id: 1,
                                basis: opened_basis,
                                plan: OperatorPlan::Sequence(plan),
                            }),
                            wait_ms: 3_000,
                            include_controls: false,
                        }),
                    },
                    None,
                )
                .await
        }
    });

    gate.reached.notified().await;
    let _ = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("cancel"),
                action: Box::new(OperatorSessionAction::Cancel {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command_id: 1,
                }),
            },
            None,
        )
        .await;
    gate.release.notify_one();

    let ServiceResponse::MacOperatorSession { result: res, .. } = propose_task.await.unwrap()
    else {
        panic!("expected propose reply");
    };
    let outcome = res.propose.expect("propose outcome");
    assert_eq!(outcome.status, OperatorProposeStatus::Cancelled);
    assert_eq!(
        outcome.verified.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(outcome.skipped, vec![3, 4]);
    assert_eq!(desktop.presses().len(), 2);

    let _ = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("close"),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: opened.session_id,
                    caller_token: token,
                }),
            },
            None,
        )
        .await;

    // Short TTL automatically closes and disarms the monitor.
    let ServiceResponse::MacOperatorSession { result: short, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("short-open"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(150),
                    wait_ms: Some(1_000),
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected short open");
    };
    let short_token = short.caller_token.clone().unwrap();
    let ServiceResponse::MacOperatorSession {
        result: expired, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("short-poll"),
                action: Box::new(OperatorSessionAction::Poll {
                    session_id: short.session_id,
                    caller_token: short_token,
                    after_seq: short.last_seq,
                    wait_ms: 1_500,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected expired poll");
    };
    assert_eq!(expired.phase, OperatorSessionPhase::Closed);
}

#[tokio::test]
async fn public_operator_session_cancel_turn_and_deadline_ms() {
    use sky_cua_platform::model::{
        CuaCancelStatus, CuaRequestContext, OperatorSessionAction, OperatorSessionMode,
        OperatorSessionPhase,
    };

    let desktop = Desktop::new();
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let ctx = |turn: &str, deadline_ms: Option<u32>| CuaRequestContext {
        session_id: "ct-session".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms,
    };

    let ServiceResponse::MacOperatorSession { result: opened, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("open", None),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(30_000),
                    wait_ms: Some(2_000),
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected open");
    };
    let token = opened.caller_token.clone().unwrap();
    assert_eq!(opened.phase, OperatorSessionPhase::Ready);

    // 1. In-flight Poll registers in cua_cancellations; CancelTurn returns CancelRequested.
    let opened_last_seq = opened.last_seq;
    let poll_task = tokio::spawn({
        let daemon = daemon.clone();
        let session_id = opened.session_id.clone();
        let token = token.clone();
        async move {
            daemon
                .handle_arc_with_peer(
                    ServiceRequest::MacOperatorSession {
                        context: CuaRequestContext {
                            session_id: "ct-session".into(),
                            turn_id: "poll-cancel".into(),
                            appshot_id: None,
                            deadline_ms: None,
                        },
                        action: Box::new(OperatorSessionAction::Poll {
                            session_id,
                            caller_token: token,
                            after_seq: opened_last_seq,
                            wait_ms: 5_000,
                            include_controls: false,
                        }),
                    },
                    None,
                )
                .await
        }
    });

    tokio::time::timeout(LIMIT, async {
        while !daemon
            .cua_cancellations
            .lock()
            .unwrap()
            .contains_key(&("ct-session".to_string(), "poll-cancel".to_string()))
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("poll turn should register in cua_cancellations");

    let cancel_reply = daemon
        .handle_arc_with_peer(
            ServiceRequest::CancelTurn {
                session_id: "ct-session".into(),
                turn_id: "poll-cancel".into(),
                reason: "user_cancelled".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            cancel_reply,
            ServiceResponse::CancelTurn {
                status: CuaCancelStatus::CancelRequested,
                ..
            }
        ),
        "expected CancelRequested, got {cancel_reply:?}"
    );
    let poll_reply = poll_task.await.unwrap();
    assert!(
        matches!(
            poll_reply,
            ServiceResponse::Error { ref code, .. } if code == "SKY_CUA_TURN_CANCELLED"
        ),
        "expected SKY_CUA_TURN_CANCELLED, got {poll_reply:?}"
    );

    // 2. context.deadline_ms bounds waiting Poll and returns SKY_CUA_DEADLINE_EXCEEDED.
    let deadline_reply = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("poll-deadline", Some(40)),
                action: Box::new(OperatorSessionAction::Poll {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    after_seq: opened.last_seq,
                    wait_ms: 5_000,
                    include_controls: false,
                }),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            deadline_reply,
            ServiceResponse::Error { ref code, .. } if code == "SKY_CUA_DEADLINE_EXCEEDED"
        ),
        "expected SKY_CUA_DEADLINE_EXCEEDED, got {deadline_reply:?}"
    );
    assert!(daemon.cua_cancellations.lock().unwrap().is_empty());

    let _ = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("close", None),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: opened.session_id,
                    caller_token: token,
                }),
            },
            None,
        )
        .await;
}

#[tokio::test]
async fn public_operator_session_propose_duplicate_zero_oversized_and_pre_admit_cancel() {
    use sky_cua_platform::model::{
        CuaRequestContext, MacSequenceStep, OperatorCommand, OperatorPlan, OperatorPress,
        OperatorProposeStatus, OperatorRefusal, OperatorSessionAction, OperatorSessionMode,
        OperatorSessionPhase,
    };

    let desktop = Desktop::new();
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let ctx = |turn: &str| CuaRequestContext {
        session_id: "pipe-safety".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms: None,
    };

    let ServiceResponse::MacOperatorSession { result: opened, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("open"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(30_000),
                    wait_ms: Some(2_000),
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected open");
    };
    let token = opened.caller_token.clone().unwrap();
    let press_cmd = |id: u64, basis: Basis, snapshot_id: String, expected: &str| OperatorCommand {
        id,
        basis,
        plan: OperatorPlan::Press(OperatorPress {
            window: window(),
            snapshot_id,
            step: MacSequenceStep {
                id: 1,
                element_index: 0,
                effect: MacEffect::WindowTitle {
                    expected: expected.to_owned(),
                },
            },
        }),
    };

    // 1. command_id == 0 with wait_ms == 0 must return Refused(Duplicate), never Admitted.
    let ServiceResponse::MacOperatorSession { result: zero, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("zero"),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command: Box::new(press_cmd(
                        0,
                        opened.basis,
                        opened.snapshot_id.clone().unwrap(),
                        "0 North",
                    )),
                    wait_ms: 0,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected zero reply");
    };
    let zero_out = zero.propose.expect("zero propose outcome");
    assert_eq!(zero_out.status, OperatorProposeStatus::Refused);
    assert_eq!(zero_out.refusal, Some(OperatorRefusal::Duplicate));

    // 2. Oversized Propose (> 64 KiB) is rejected as SKY_CUA_INVALID_ARGUMENT without closing the session.
    let oversized = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("oversized"),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command: Box::new(press_cmd(1, opened.basis, "s".repeat(70_000), "1 North")),
                    wait_ms: 500,
                    include_controls: false,
                }),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            oversized,
            ServiceResponse::Error { ref code, .. } if code == "SKY_CUA_INVALID_ARGUMENT"
        ),
        "expected SKY_CUA_INVALID_ARGUMENT for oversized propose, got {oversized:?}"
    );

    // Session is still healthy and executes command 1.
    let ServiceResponse::MacOperatorSession { result: first, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("first"),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command: Box::new(press_cmd(
                        1,
                        opened.basis,
                        opened.snapshot_id.clone().unwrap(),
                        "1 North",
                    )),
                    wait_ms: 2_000,
                    include_controls: true,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected first press reply");
    };
    assert_eq!(
        first.propose.as_ref().unwrap().status,
        OperatorProposeStatus::Verified
    );
    assert_eq!(first.phase, OperatorSessionPhase::Ready);

    // 3. Duplicate command_id == 1 with wait_ms == 0 must return Refused(Duplicate), never Admitted.
    let ServiceResponse::MacOperatorSession { result: dup, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("dup"),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command: Box::new(press_cmd(
                        1,
                        first.basis,
                        first.snapshot_id.clone().unwrap(),
                        "1 North",
                    )),
                    wait_ms: 0,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected dup reply");
    };
    let dup_out = dup.propose.expect("dup outcome");
    assert_eq!(dup_out.status, OperatorProposeStatus::Refused);
    assert_eq!(dup_out.refusal, Some(OperatorRefusal::Duplicate));

    // 4. Pre-admit cancellation prevents a queued command from executing even when later admitted.
    let mut machine = crate::daemon::operator::machine::Machine::begin(
        "m-1".into(),
        OWNER,
        window(),
        tokio::time::Instant::now(),
    );
    let now = tokio::time::Instant::now();
    machine.authorize(Scope::Mutation, TTL, now);
    let ticket = machine.begin_read().unwrap();
    machine.observed(
        ticket.number,
        Ok(crate::daemon::operator::machine::Observation {
            appshot_id: "shot-1".into(),
            snapshot_id: "snap-1".into(),
            bounds: None,
            controls: Arc::new(crate::daemon::operator::contract::ControlMap::new(
                Some("Start"),
                &[],
            )),
            actionable: true,
            changed: false,
        }),
    );
    let basis = machine.basis();
    machine.cancel_queued_or_running(2, now);
    let res = machine.admit(press_cmd(2, basis, "snap-1".into(), "2 North"), now);
    assert!(res.is_err(), "pre-cancelled command must not be admitted");
    assert_eq!(
        machine.phase(),
        crate::daemon::operator::machine::Phase::Ready,
        "observation must remain intact when pre-cancelled command is skipped"
    );

    let _ = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("close"),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: opened.session_id,
                    caller_token: token,
                }),
            },
            None,
        )
        .await;
}

#[tokio::test(start_paused = true)]
async fn public_operator_session_resume_settle_at_max_2000ms_succeeds() {
    use sky_cua_platform::model::{
        CuaRequestContext, OPERATOR_SESSION_MAX_SETTLE_MS, OperatorSessionAction,
        OperatorSessionMode, OperatorSessionPhase,
    };

    let desktop = Desktop::new();
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let ctx = |turn: &str| CuaRequestContext {
        session_id: "settle-max".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms: None,
    };

    let ServiceResponse::MacOperatorSession { result: opened, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("open"),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(30_000),
                    wait_ms: Some(2_000),
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected open");
    };
    let token = opened.caller_token.clone().unwrap();
    assert_eq!(opened.phase, OperatorSessionPhase::Ready);

    // Pause via local activity, leave input idle, and resume with settle_ms == 2000.
    desktop.person.does(Interruption::Activity);
    let ServiceResponse::MacOperatorSession { result: paused, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("poll-pause"),
                action: Box::new(OperatorSessionAction::Poll {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    after_seq: opened.last_seq,
                    wait_ms: 1_000,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected paused poll");
    };
    assert_eq!(paused.phase, OperatorSessionPhase::Paused);

    let ServiceResponse::MacOperatorSession {
        result: resumed, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("resume-max"),
                action: Box::new(OperatorSessionAction::Resume {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    settle_ms: Some(OPERATOR_SESSION_MAX_SETTLE_MS),
                    wait_ms: Some(2_000),
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected resume at settle_ms == 2000 to succeed");
    };
    assert_eq!(resumed.phase, OperatorSessionPhase::Ready);

    let _ = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("close"),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: opened.session_id,
                    caller_token: token,
                }),
            },
            None,
        )
        .await;
}

#[tokio::test]
async fn public_operator_session_read_only_resume_cancel_and_concurrent_close() {
    use sky_cua_platform::model::{
        CuaCancelStatus, CuaRequestContext, OperatorSessionAction, OperatorSessionMode,
        OperatorSessionPhase,
    };

    let mut desktop = Desktop::new();
    let gate = Gate::default();
    desktop.pixels = Some(gate.clone());
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let ctx = |turn: &str| CuaRequestContext {
        session_id: "ro-race".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms: None,
    };

    // Open read_only (release the pixel gate once so initial open completes).
    let open_task = tokio::spawn({
        let daemon = daemon.clone();
        async move {
            daemon
                .handle_arc_with_peer(
                    ServiceRequest::MacOperatorSession {
                        context: CuaRequestContext {
                            session_id: "ro-race".into(),
                            turn_id: "open".into(),
                            appshot_id: None,
                            deadline_ms: None,
                        },
                        action: Box::new(OperatorSessionAction::Open {
                            target: Some(window()),
                            frontmost: false,
                            mode: OperatorSessionMode::ReadOnly,
                            ttl_ms: Some(30_000),
                            wait_ms: None,
                            include_controls: false,
                        }),
                    },
                    None,
                )
                .await
        }
    });
    gate.reached.notified().await;
    gate.release.notify_one();
    let ServiceResponse::MacOperatorSession { result: opened, .. } = open_task.await.unwrap()
    else {
        panic!("expected read_only open");
    };
    let token = opened.caller_token.clone().unwrap();
    assert_eq!(opened.phase, OperatorSessionPhase::Ready);

    // Pause, then start Resume and cancel it while read_only_observe is blocked.
    let _ = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("pause-1"),
                action: Box::new(OperatorSessionAction::Pause {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                }),
            },
            None,
        )
        .await;

    let resume_cancel_task = tokio::spawn({
        let daemon = daemon.clone();
        let sid = opened.session_id.clone();
        let tok = token.clone();
        async move {
            daemon
                .handle_arc_with_peer(
                    ServiceRequest::MacOperatorSession {
                        context: CuaRequestContext {
                            session_id: "ro-race".into(),
                            turn_id: "resume-cancel".into(),
                            appshot_id: None,
                            deadline_ms: None,
                        },
                        action: Box::new(OperatorSessionAction::Resume {
                            session_id: sid,
                            caller_token: tok,
                            settle_ms: None,
                            wait_ms: None,
                            include_controls: false,
                        }),
                    },
                    None,
                )
                .await
        }
    });
    gate.reached.notified().await;
    let cancel_reply = daemon
        .handle_arc_with_peer(
            ServiceRequest::CancelTurn {
                session_id: "ro-race".into(),
                turn_id: "resume-cancel".into(),
                reason: "user_cancelled".into(),
            },
            None,
        )
        .await;
    assert!(matches!(
        cancel_reply,
        ServiceResponse::CancelTurn {
            status: CuaCancelStatus::CancelRequested,
            ..
        }
    ));
    let cancelled_resume = resume_cancel_task.await.unwrap();
    assert!(
        matches!(
            cancelled_resume,
            ServiceResponse::Error { ref code, .. } if code == "SKY_CUA_TURN_CANCELLED"
        ),
        "expected SKY_CUA_TURN_CANCELLED, got {cancelled_resume:?}"
    );
    // The cancelled select! already dropped the in-flight capture future, so
    // do not call gate.release.notify_one() here (that would store a stray permit
    // that lets the next read pass the gate before concurrent close runs).

    // Session must be restored to Paused (not wedged in Observing).
    let ServiceResponse::MacOperatorSession {
        result: after_cancel,
        ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("poll-after-cancel"),
                action: Box::new(OperatorSessionAction::Poll {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    after_seq: 0,
                    wait_ms: 0,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected poll after cancelled resume");
    };
    assert_eq!(after_cancel.phase, OperatorSessionPhase::Paused);

    // Now start Resume again, and while read_only_observe is in flight, Close concurrently.
    let resume_close_task = tokio::spawn({
        let daemon = daemon.clone();
        let sid = opened.session_id.clone();
        let tok = token.clone();
        async move {
            daemon
                .handle_arc_with_peer(
                    ServiceRequest::MacOperatorSession {
                        context: CuaRequestContext {
                            session_id: "ro-race".into(),
                            turn_id: "resume-vs-close".into(),
                            appshot_id: None,
                            deadline_ms: None,
                        },
                        action: Box::new(OperatorSessionAction::Resume {
                            session_id: sid,
                            caller_token: tok,
                            settle_ms: None,
                            wait_ms: None,
                            include_controls: false,
                        }),
                    },
                    None,
                )
                .await
        }
    });
    gate.reached.notified().await;
    let ServiceResponse::MacOperatorSession { result: closed, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("close-concurrent"),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected concurrent close");
    };
    assert_eq!(closed.phase, OperatorSessionPhase::Closed);

    // Let the in-flight observation finish; it must NOT resurrect Closed to Ready.
    gate.release.notify_one();
    let ServiceResponse::MacOperatorSession {
        result: late_resume,
        ..
    } = resume_close_task.await.unwrap()
    else {
        panic!("expected late resume response");
    };
    assert_eq!(late_resume.phase, OperatorSessionPhase::Closed);

    // Session remains removed from read_only map.
    let gone = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("poll-gone"),
                action: Box::new(OperatorSessionAction::Poll {
                    session_id: opened.session_id,
                    caller_token: token,
                    after_seq: 0,
                    wait_ms: 0,
                    include_controls: false,
                }),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            gone,
            ServiceResponse::Error { ref code, .. } if code == "SKY_CUA_OPERATOR_NOT_FOUND"
        ),
        "expected SKY_CUA_OPERATOR_NOT_FOUND, got {gone:?}"
    );
}

#[tokio::test]
async fn public_operator_session_propose_wait_zero_returns_admitted_immediately_while_press_is_gated()
 {
    use sky_cua_platform::model::{
        CuaRequestContext, OperatorCommand, OperatorPlan, OperatorProposeStatus,
        OperatorSessionAction, OperatorSessionMode, OperatorSessionPhase,
    };

    let mut desktop = Desktop::new();
    let gate = Gate::default();
    desktop.settle = Some((0, gate.clone()));
    let daemon = Arc::new(daemon_with_backend(Box::new(desktop.clone())));
    let ctx = |turn: &str, deadline_ms: Option<u32>| CuaRequestContext {
        session_id: "admit-wake".into(),
        turn_id: turn.into(),
        appshot_id: None,
        deadline_ms,
    };

    let ServiceResponse::MacOperatorSession { result: opened, .. } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("open", None),
                action: Box::new(OperatorSessionAction::Open {
                    target: Some(window()),
                    frontmost: false,
                    mode: OperatorSessionMode::Full,
                    ttl_ms: Some(30_000),
                    wait_ms: Some(1_000),
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected full open");
    };
    let token = opened.caller_token.clone().unwrap();
    assert_eq!(opened.phase, OperatorSessionPhase::Ready);

    // Step 0 is gated before verification. With wait_ms = 0 and a tight
    // context deadline (300 ms), propose must wake immediately on admission
    // (`Ready -> Working`) and return `Admitted` without stalling or cancelling.
    let started = std::time::Instant::now();
    let ServiceResponse::MacOperatorSession {
        result: proposed, ..
    } = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("propose-wait-zero", Some(300)),
                action: Box::new(OperatorSessionAction::Propose {
                    session_id: opened.session_id.clone(),
                    caller_token: token.clone(),
                    command: Box::new(OperatorCommand {
                        id: 1,
                        basis: opened.basis,
                        plan: OperatorPlan::Sequence(sequence_plan(
                            1,
                            opened.snapshot_id.as_deref().unwrap(),
                        )),
                    }),
                    wait_ms: 0,
                    include_controls: false,
                }),
            },
            None,
        )
        .await
    else {
        panic!("expected immediate admitted propose response");
    };
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "wait_ms=0 propose stalled for {:?}",
        started.elapsed()
    );
    let outcome = proposed.propose.expect("propose outcome");
    assert_eq!(outcome.command_id, 1);
    assert_eq!(outcome.status, OperatorProposeStatus::Admitted);

    // Release step 0's gate; the admitted command must finish normally (not cancelled).
    gate.reached.notified().await;
    gate.release.notify_one();

    let mut after_seq = opened.last_seq;
    let mut saw_done = false;
    let poll_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !saw_done && std::time::Instant::now() < poll_deadline {
        let ServiceResponse::MacOperatorSession { result: polled, .. } = daemon
            .handle_arc_with_peer(
                ServiceRequest::MacOperatorSession {
                    context: ctx(&format!("poll-{after_seq}"), None),
                    action: Box::new(OperatorSessionAction::Poll {
                        session_id: opened.session_id.clone(),
                        caller_token: token.clone(),
                        after_seq,
                        wait_ms: 500,
                        include_controls: false,
                    }),
                },
                None,
            )
            .await
        else {
            panic!("expected poll response");
        };
        if polled.events.iter().any(|ev| {
            matches!(
                ev.event,
                sky_cua_platform::model::OperatorEventKind::Verified {
                    command: 1,
                    remaining: 0,
                    ..
                }
            )
        }) {
            saw_done = true;
        }
        after_seq = polled.last_seq;
    }
    assert!(
        saw_done,
        "expected final Verified(remaining=0) event for command 1"
    );
    assert_eq!(desktop.presses(), all(1));

    let _ = daemon
        .handle_arc_with_peer(
            ServiceRequest::MacOperatorSession {
                context: ctx("close", None),
                action: Box::new(OperatorSessionAction::Close {
                    session_id: opened.session_id,
                    caller_token: token,
                }),
            },
            None,
        )
        .await;
}

fn sequence_plan(command_id: u64, snapshot_id: &str) -> sky_cua_platform::model::MacSequence {
    let deadline_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 4_000;
    sky_cua_platform::model::MacSequence {
        window: window(),
        snapshot_id: snapshot_id.to_owned(),
        deadline_unix_ms,
        background_only: false,
        reversible_presses: KEYS.iter().map(|k| (*k).to_owned()).collect(),
        steps: KEYS
            .iter()
            .enumerate()
            .map(|(i, key)| sky_cua_platform::model::MacSequenceStep {
                id: (i + 1) as u16,
                element_index: i,
                effect: MacEffect::WindowTitle {
                    expected: format!("{command_id} {key}"),
                },
            })
            .collect(),
    }
}
