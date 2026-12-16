//! The whole session against a fake desktop that logs every press beside the
//! interruptions already in force.
use super::*;
use crate::daemon::operator::contract::{
    Basis, Body, CancelReason, Cause, CloseReason, Command, Kind, Message, PauseReason, Refusal,
};
use crate::daemon::operator::machine::{IDLE, JOURNAL, Scope};
use crate::daemon::operator::tests::{OWNER, Rng, window};
use crate::daemon::operator::{Consent, Control, Planner, Subscriber};
use crate::snapshot_manager::DRAG_CALLER;
use sky_cua_platform::backend::ActionTargeting;
use sky_cua_platform::early_read::{self, EarlyTree};
use sky_cua_platform::local_control::{Interruption, LocalControl, OnInterrupt};
use sky_cua_platform::model::{
    AppShotEnvelope, MacEffect, MacEffectOutcome, MacEffectReceipt, MacSequenceDispatch,
    ObservationClose, ObservationEvidence as Evidence,
};
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;

const LIMIT: Duration = Duration::from_secs(5);
const TTL: Duration = Duration::from_secs(60);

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

/// Holds one native step at a chosen point.
#[derive(Clone, Default)]
struct Gate {
    reached: Arc<Notify>,
    release: Arc<Notify>,
}

impl Gate {
    async fn pass(&self) {
        self.reached.notify_one();
        self.release.notified().await;
    }
}

/// What happens to the window between its Accessibility read and its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    LabelSwap,
    Moved,
    Sheet,
    LostConfidence,
    Unreadable,
}

/// A stand-in for the person at the Mac and the monitor that notices them.
#[derive(Default)]
struct Person {
    monitor: Mutex<Option<OnInterrupt>>,
    refuses: Mutex<Option<Interruption>>,
    holds_input: AtomicBool,
    interruptions: AtomicU64,
    armed: AtomicUsize,
    disarmed: AtomicUsize,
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
        !self.0.holds_input.load(Ordering::SeqCst) && self.mark() == mark
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.0.disarmed.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Opens {
    #[default]
    Live,
    Fails,
    Never,
}

/// A stand-in for the stream. Observations are verified only while it is live.
#[derive(Default)]
struct Preview {
    opens: Mutex<Opens>,
    opened: AtomicUsize,
    live: Mutex<Option<CuaCancellation>>,
    started: tokio::sync::Notify,
    /// The window moved, so the stream ends by itself.
    lost: tokio::sync::Notify,
    ended: tokio::sync::Notify,
}

impl Preview {
    fn is_live(&self) -> bool {
        let live = self.live.lock().unwrap();
        live.as_ref().is_some_and(|ended| !ended.is_cancelled())
    }

    fn opened(&self) -> usize {
        self.opened.load(Ordering::SeqCst)
    }
}

#[derive(Clone)]
struct Desktop {
    window: WindowBackend,
    person: Arc<Person>,
    preview: Arc<Preview>,
    log: Arc<Mutex<Vec<Entry>>>,
    revision: Arc<AtomicU64>,
    cleanups: Arc<AtomicUsize>,
    /// Writes that carry no operator command.
    outside: Arc<AtomicUsize>,
    /// Holds this step after its press and before its proof.
    settle: Option<(usize, Gate)>,
    /// Holds native cleanup after a cancelled press.
    cleanup: Option<Gate>,
    /// Holds every read after its Accessibility tree and before its pixels.
    pixels: Option<Gate>,
    /// Applies to one read.
    change: Arc<Mutex<Option<Change>>>,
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
            preview: Arc::default(),
            log: Arc::default(),
            revision: Arc::default(),
            cleanups: Arc::default(),
            outside: Arc::default(),
            settle: None,
            cleanup: None,
            pixels: None,
            change: Arc::default(),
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

    async fn finish_read(&self, state: &AppStateSnapshot) -> Result<(), BackendError> {
        early_read::publish(EarlyTree {
            snapshot_id: &state.snapshot_id,
            window_title: state
                .focused_app
                .as_ref()
                .and_then(|app| app.window_title.as_deref()),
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
        Ok(())
    }

    fn swap_labels(&self, state: &mut AppStateSnapshot) {
        if !state.elements.is_empty() && self.takes(Change::LabelSwap) {
            let north = state.elements[0].name.take();
            state.elements[0].name = state.elements[1].name.take();
            state.elements[1].name = north;
        }
    }

    /// Every observation has a mark, and the mark never changes by itself.
    fn mark(&self) -> Option<ObservationMark> {
        sequence::mark(&WindowBackend {
            fault: Some(sequence::Fault::Lose(usize::MAX, |_| {})),
            ..self.window.clone()
        })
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
        // A target without an ID, such as a title, names the shared window.
        let id = target.window_id.clone().unwrap_or_else(|| "34".into());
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
        let state = self.window.screenshot(target, display).await?;
        // Only the Mac reads the tree and the pixels together.
        self.finish_read(&state).await?;
        Ok(state)
    }

    async fn get_app_state_for_window(
        &self,
        window: &WindowInfo,
        mode: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        let mut state = self.window.get_app_state_for_window(window, mode).await?;
        if mode == CaptureScreenMode::Always {
            self.finish_read(&state).await?;
        }
        self.swap_labels(&mut state);
        Ok(state)
    }

    async fn open_observation(
        &self,
        _: &WindowInfo,
    ) -> Result<Option<ObservationMark>, BackendError> {
        Ok(self.mark())
    }

    async fn sample_observation(&self, _: &ObservationMark) -> Option<ObservationMark> {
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
        let evidence = |change, otherwise| {
            if self.takes(change) {
                otherwise
            } else {
                Evidence::Unchanged
            }
        };
        ObservationClose {
            now: Some(now),
            attachments: evidence(Change::Sheet, Evidence::Changed),
            pixels: if self.preview.is_live() {
                evidence(Change::LostConfidence, Evidence::Unconfirmed)
            } else {
                Evidence::Missing
            },
            semantics: Evidence::Unchanged,
            effect_pending: false,
        }
    }

    fn action_targeting(&self) -> ActionTargeting {
        ActionTargeting::RequestWindow
    }

    async fn execute_action(&self, _: ActionRequest) -> Result<ActionOutcome, BackendError> {
        Ok(self.count_outside())
    }

    async fn activate_window(&self, _: WindowTarget) -> Result<ActionOutcome, BackendError> {
        Ok(self.count_outside())
    }

    async fn hold_preview(&self, target: &MacWindowTarget, revoked: CuaCancellation) {
        assert_eq!(*target, window());
        let preview = &self.preview;
        preview.opened.fetch_add(1, Ordering::SeqCst);
        self.wander().await;
        let opens = *preview.opens.lock().unwrap();
        match opens {
            Opens::Live => {}
            Opens::Fails => return,
            Opens::Never => std::future::pending().await,
        }
        *preview.live.lock().unwrap() = Some(revoked.clone());
        preview.started.notify_one();
        tokio::select! {
            () = revoked.cancelled() => {}
            () = preview.lost.notified() => {}
        }
        *preview.live.lock().unwrap() = None;
        preview.ended.notify_one();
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
struct Host {
    daemon: Arc<ServiceDaemon>,
    desktop: Desktop,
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
        let (operator, consent) =
            DRAG_CALLER.sync_scope(Some(OWNER), || daemon.begin_operator(window()))?;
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
        self.until(|kind| match kind {
            Kind::Ready {
                basis, snapshot_id, ..
            } => Some((*basis, snapshot_id.clone())),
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

    async fn authorized(desktop: Desktop) -> (Self, (Basis, String)) {
        let mut host = Self::begin(desktop).await;
        host.consent.authorize(Scope::Mutation, TTL);
        let ready = host.ready().await;
        (host, ready)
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
        let reason = self
            .until(|kind| match kind {
                Kind::Closed { reason } => Some(*reason),
                _ => None,
            })
            .await;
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
fn propose(id: u64, (basis, snapshot): &(Basis, String)) -> Body {
    let steps: Vec<_> = (0..4)
        .map(|i| {
            json!({"id": 11 + i, "element_index": i,
                "effect": {"kind": "window_title", "expected": format!("{id} Süd 東 {i}")}})
        })
        .collect();
    let plan = serde_json::from_value(json!({
        "kind": "sequence",
        "window": window(),
        "snapshot_id": snapshot,
        "deadline_unix_ms": chrono::Utc::now().timestamp_millis() + 4_000,
        "background_only": false,
        "reversible_presses": ["North", "South", "East", "West"],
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
    let (mut host, ready) = Host::authorized(desktop).await;
    host.send(propose(1, &ready)).await;
    gate.reached.notified().await;
    host.served.abort();
    let possible = host
        .until(|kind| match kind {
            Kind::Unknown { possible_write, .. } => Some(*possible_write),
            _ => None,
        })
        .await;
    assert_eq!(possible, Some(12));
    assert!(host.control.closed());
    assert_eq!(host.desktop.presses(), [(1, 0), (1, 1)]);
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
    let possible = |kind: &Kind| match kind {
        Kind::Unknown { possible_write, .. } => Some(*possible_write),
        _ => None,
    };
    assert_eq!(host.until(possible).await, Some(11));
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert_eq!(host.desktop.presses(), [(2, 0), (3, 0)]);
}

/// Holds a plan made from the Accessibility tree of a read that has no
/// pixels yet.
async fn planned_early() -> (Host, Gate, (Basis, String)) {
    let gate = Gate::default();
    let mut host = Host::begin(Desktop {
        pixels: Some(gate.clone()),
        ..Desktop::new()
    })
    .await;
    host.consent.authorize(Scope::Preview, TTL);
    host.desktop.preview.started.notified().await;
    host.consent.authorize(Scope::Mutation, TTL);
    gate.reached.notified().await;
    let early = host.planning().await;
    let controls = host.planner.controls(&early.1).unwrap();
    let names: Vec<_> = controls.controls.iter().map(|c| c.name.clone()).collect();
    assert_eq!(names[..2], [Some("North".into()), Some("South".into())]);

    host.send(propose(1, &early)).await;
    // This refusal shows that the first plan has arrived and waits.
    host.send(propose(2, &early)).await;
    assert_eq!(host.until(refused).await, (2, Refusal::Busy));
    assert!(host.desktop.presses().is_empty());
    (host, gate, early)
}

#[tokio::test]
async fn operator_runs_an_early_plan_once_the_whole_read_confirms_it() {
    let (mut host, gate, early) = planned_early().await;
    gate.release.notify_one();
    assert_eq!(host.ready().await, early);
    assert_eq!(host.until(done).await, 1);
    assert_eq!(host.desktop.presses(), all(1));
}

#[tokio::test]
async fn operator_drops_an_early_plan_when_the_window_changed_under_it() {
    for change in [
        Change::LabelSwap,
        Change::Moved,
        Change::Sheet,
        Change::LostConfidence,
    ] {
        let (mut host, gate, early) = planned_early().await;
        *host.desktop.change.lock().unwrap() = Some(change);
        gate.release.notify_one();
        let dropped = host.until(refused).await;
        assert_eq!(dropped, (1, Refusal::Stale), "{change:?}");
        if matches!(change, Change::Moved | Change::Sheet) {
            // The service discards that read and takes a new one.
            assert_ne!(host.planning().await.1, early.1, "{change:?}");
            gate.reached.notified().await;
            gate.release.notify_one();
        }
        let ready = host.ready().await;
        assert!(ready.0.observation > early.0.observation, "{change:?}");
        assert!(host.desktop.change.lock().unwrap().is_none(), "{change:?}");
        assert!(host.desktop.presses().is_empty(), "{change:?}");

        // A plan against the finished observation can still run. The same
        // plan is enough when only the evidence was missing.
        if change == Change::LostConfidence {
            assert_eq!(ready.1, early.1);
            host.send(propose(3, &ready)).await;
            assert_eq!(host.until(done).await, 3);
            assert_eq!(host.desktop.presses(), all(3));
        }
    }
}

#[tokio::test]
async fn operator_drops_an_early_plan_when_the_read_fails_or_the_user_stops_it() {
    let (mut host, gate, _) = planned_early().await;
    *host.desktop.change.lock().unwrap() = Some(Change::Unreadable);
    gate.release.notify_one();
    assert_eq!(host.until(refused).await, (1, Refusal::Stale));
    assert_eq!(host.until(paused).await, PauseReason::ObservationFailed);
    assert!(host.desktop.presses().is_empty());

    let (mut host, gate, _) = planned_early().await;
    host.control.stop();
    assert_eq!(host.until(refused).await, (1, Refusal::Stale));
    gate.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert!(host.desktop.presses().is_empty());
}

#[tokio::test]
async fn operator_opens_a_preview_only_while_its_own_grant_is_live() {
    let (mut host, first) = Host::authorized(Desktop::new()).await;
    let preview = host.desktop.preview.clone();
    assert_eq!(preview.opened(), 0, "mutation shares no preview");

    host.consent.authorize(Scope::Preview, TTL);
    preview.started.notified().await;
    assert_eq!(preview.opened(), 1);
    // The session reads and presses without opening another.
    host.send(propose(1, &first)).await;
    let ready = host.ready().await;
    assert_eq!((preview.opened(), preview.is_live()), (1, true));

    // One that ended by itself is replaced, at the next read at the latest.
    preview.lost.notify_one();
    preview.ended.notified().await;
    host.send(propose(2, &ready)).await;
    preview.started.notified().await;
    assert_eq!(preview.opened(), 2);
    let ready = host.ready().await;

    host.control.revoke(Scope::Preview);
    assert!(!preview.is_live(), "this needed no task or queue");
    host.send(propose(3, &ready)).await;
    host.ready().await;
    assert_eq!(preview.opened(), 2);
    assert_eq!(host.desktop.presses(), [all(1), all(2), all(3)].concat());
}

#[tokio::test]
async fn operator_drops_a_waiting_plan_when_its_preview_grant_ends() {
    for end in ["revoked", "expired"] {
        let (mut host, gate, early) = planned_early().await;
        if end == "revoked" {
            host.control.revoke(Scope::Preview);
        } else {
            host.consent
                .authorize(Scope::Preview, Duration::from_millis(1));
        }
        assert_eq!(host.until(refused).await, (1, Refusal::Stale), "{end}");
        assert!(!host.desktop.preview.is_live(), "{end}");
        assert!(host.desktop.presses().is_empty(), "{end}");

        // The read goes on, and the same plan can follow its result.
        gate.release.notify_one();
        let ready = host.ready().await;
        assert_eq!(ready.1, early.1, "{end}");
        host.send(propose(3, &ready)).await;
        assert_eq!(host.until(done).await, 3, "{end}");
        assert_eq!(host.desktop.preview.opened(), 1, "{end}");
    }

    type End = fn(&Host);
    let closes: [(End, CloseReason); 2] = [
        (|host| host.control.stop(), CloseReason::Requested),
        (
            |host| host.desktop.person.does(Interruption::Escape),
            CloseReason::Escape,
        ),
    ];
    for (close, reason) in closes {
        let (mut host, gate, _) = planned_early().await;
        close(&host);
        assert!(!host.desktop.preview.is_live(), "{reason:?}");
        assert_eq!(host.until(refused).await, (1, Refusal::Stale));
        gate.release.notify_one();
        assert_eq!(host.closed().await, reason);
        assert!(host.desktop.presses().is_empty(), "{reason:?}");
    }

    let (host, _gate, _) = planned_early().await;
    let preview = host.desktop.preview.clone();
    host.served.abort();
    assert!(host.served.await.unwrap_err().is_cancelled());
    assert!(!preview.is_live(), "a lost session shares nothing");
}

#[tokio::test]
async fn operator_never_waits_for_a_preview() {
    for opens in [Opens::Fails, Opens::Never] {
        let mut host = Host::begin(Desktop::new()).await;
        let preview = host.desktop.preview.clone();
        *preview.opens.lock().unwrap() = opens;
        host.consent.authorize(Scope::Preview, TTL);
        host.consent.authorize(Scope::Mutation, TTL);
        let early = host.planning().await;
        let ready = host.ready().await;
        assert_eq!(early.1, ready.1, "{opens:?}");
        host.send(propose(1, &ready)).await;
        assert_eq!(host.until(done).await, 1, "{opens:?}");
        host.ready().await;
        // A failing one is tried again for each read, never in a loop.
        let tries = if opens == Opens::Fails { 3 } else { 1 };
        assert!((1..=tries).contains(&preview.opened()), "{opens:?}");
        host.control.stop();
        assert_eq!(host.closed().await, CloseReason::Requested);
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
        assert!(host.control.closed());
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
    gate.release.notify_one();
    let ready = host.ready().await;
    assert!(host.desktop.presses().is_empty());
    host.send(propose(3, &ready)).await;
    assert_eq!(host.until(done).await, 3);
    assert_eq!(host.desktop.presses(), all(3));

    let person = host.desktop.person.clone();
    assert_eq!(person.armed.load(Ordering::SeqCst), 1);
    host.control.stop();
    gate.release.notify_one();
    assert_eq!(host.closed().await, CloseReason::Requested);
    assert_eq!(person.disarmed.load(Ordering::SeqCst), 1);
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
}

type Write = fn(&AppShotEnvelope) -> serde_json::Value;

/// Every way that another caller can write to the shared window.
const WRITES: [(&str, Write); 5] = [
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
        let mut click = super::super::request(ActionName::Click, json!({"x": 5.0, "y": 1.0}));
        click.appshot_id = Some(shot.appshot_id.clone());
        click.snapshot_id = Some(shot.action_snapshot.snapshot_id.clone());
        serde_json::to_value(ServiceRequest::ExecuteAction {
            request: Box::new(click),
        })
        .unwrap()
    }),
    ("activation by title", |_| {
        serde_json::to_value(ServiceRequest::ActivateWindow {
            target: WindowTarget {
                title: Some("Fake window".into()),
                ..Default::default()
            },
            context: None,
            background_only: false,
        })
        .unwrap()
    }),
];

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
        host.consent.authorize(Scope::Preview, TTL);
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
