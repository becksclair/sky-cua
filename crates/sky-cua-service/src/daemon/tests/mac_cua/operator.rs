//! The whole session against a fake desktop that logs every press beside the
//! interruptions already in force.
use super::*;
use crate::daemon::operator::contract::{
    Basis, Body, CancelReason, Cause, CloseReason, Command, Kind, Message, PauseReason, Refusal,
};
use crate::daemon::operator::machine::{JOURNAL, Scope};
use crate::daemon::operator::tests::{OWNER, Rng, window};
use crate::daemon::operator::{Consent, Control, Subscriber};
use crate::snapshot_manager::DRAG_CALLER;
use sky_cua_platform::model::{MacEffectOutcome, MacEffectReceipt, MacSequenceDispatch};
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

#[derive(Clone)]
struct Desktop {
    window: WindowBackend,
    log: Arc<Mutex<Vec<Entry>>>,
    revision: Arc<AtomicU64>,
    cleanups: Arc<AtomicUsize>,
    /// Holds this step after its press and before its proof.
    settle: Option<(usize, Gate)>,
    /// Holds native cleanup after a cancelled press.
    cleanup: Option<Gate>,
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
            log: Arc::default(),
            revision: Arc::default(),
            cleanups: Arc::default(),
            settle: None,
            cleanup: None,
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

    fn mark(&self, entry: Entry) {
        self.log.lock().unwrap().push(entry);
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
        self.window.resolve_window_target(target).await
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
        self.window.screenshot(target, display).await
    }

    async fn get_app_state_for_window(
        &self,
        window: &WindowInfo,
        mode: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        self.window.get_app_state_for_window(window, mode).await
    }

    async fn execute_action(&self, _: ActionRequest) -> Result<ActionOutcome, BackendError> {
        unreachable!()
    }

    async fn execute_sequence_step(
        &self,
        dispatch: MacSequenceDispatch<'_>,
        cancel: CuaCancellation,
    ) -> Result<MacEffectReceipt, BackendError> {
        self.wander().await;
        let step = dispatch.position;
        let title = dispatch.plan.steps[step].title().unwrap();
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
}

/// A local stand-in for the host and its model provider.
struct Host {
    daemon: Arc<ServiceDaemon>,
    desktop: Desktop,
    control: Control,
    consent: Consent,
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
                Kind::Ready {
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

fn all(command: u64) -> Vec<(u64, usize)> {
    (0..4).map(|step| (command, step)).collect()
}

fn refused(kind: &Kind) -> Option<(u64, Refusal)> {
    match kind {
        Kind::Refused { command, reason } => Some((*command, *reason)),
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
    tokio::time::timeout(LIMIT, async {
        while daemon.cua_cancellations.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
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
                    desktop.mark(Entry::Revised { through: sent });
                    revised += 1;
                }
                6 => {
                    host.control.pause(PauseReason::Activity);
                    desktop.mark(Entry::Stopped { through: sent });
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
        desktop.mark(Entry::Stopped { through: sent });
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
